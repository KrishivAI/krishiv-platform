// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The system health over HTTP with the access decision `serve` uses (`RoleCheck`) and a real Postgres
//! (`KRISHIV_PLATFORM_TEST_DATABASE_URL`): an organization admin reads it, with the database part read live and the
//! schema's releases in `version`; a principal without `org_admin` gets `403`; the answer names no path.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::system_health::{
    SystemHealth, SystemPart, SystemPartFuture, mount_system_health, system_health_entries,
};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_testkit::TestDb;
use platformd::serve::RELEASE;
use platformd::system_health::{
    CollectorPart, DatabasePart, DiskPart, KeptRoot, SigningKeyPart, StoragePart,
};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const PATH: &str = "/api/v1/org/system/health";

/// A part with a minute to answer. The storage part syncs a file to disk, which on a busy machine can take longer
/// than the page's own limit; that limit has its own tests beside [`SystemHealth`].
struct Patient<P>(P);

impl<P: SystemPart> SystemPart for Patient<P> {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn limit(&self) -> Duration {
        Duration::from_secs(60)
    }

    fn read(&self, org_id: Uuid) -> SystemPartFuture {
        self.0.read(org_id)
    }
}

/// An organization with an admin and a principal that is not one.
async fn world() -> Result<(TestDb, Uuid, Uuid, Uuid), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, admin, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES \
         ($1, $2, 'service', $2::text, $2::text), ($1, $3, 'service', $3::text, $3::text)",
    )
    .bind(org)
    .bind(admin)
    .bind(other)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
    )
    .bind(org)
    .bind(admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((db, org, admin, other))
}

fn app(db: &TestDb, caller: Caller, health: &SystemHealth) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(system_health_entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(RoleCheck::new(db.store.clone())))
        .authenticate(Extension(caller));
    Ok(mount_system_health(router, health)?.finish((), FrameConfig::default())?)
}

async fn get(app: &Router) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(PATH).body(Body::empty())?)
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

fn part<'a>(body: &'a Value, name: &str) -> &'a Value {
    body["parts"]
        .as_array()
        .and_then(|parts| parts.iter().find(|p| p["part"] == name))
        .unwrap_or(&Value::Null)
}

#[tokio::test]
async fn an_org_admin_reads_it_and_another_principal_is_refused() -> TestResult {
    let (db, org, admin, other) = world().await?;
    let dir = tempfile::tempdir()?;
    let folder = dir.path().join("lake-marker-folder");
    std::fs::create_dir(&folder)?;
    std::fs::set_permissions(&folder, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    let health = SystemHealth::new(env!("CARGO_PKG_VERSION"), &RELEASE.to_string())
        .part(Arc::new(Patient(DatabasePart::new(
            db.store.clone(),
            RELEASE,
        ))))
        .part(Arc::new(Patient(StoragePart::new(Some(
            KeptRoot::at_start(&folder)?,
        )))))
        .part(Arc::new(SigningKeyPart::new(None)))
        .part(Arc::new(CollectorPart))
        .part(Arc::new(Patient(DiskPart::new([(
            folder.clone(),
            "KRISHIV_STORAGE_ROOT",
        )]))))
        .keep_for(Duration::ZERO);

    let as_admin = app(
        &db,
        Caller {
            org_id: org,
            principal_id: admin,
        },
        &health,
    )?;
    let (status, body) = get(&as_admin).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<_> = body["parts"]
        .as_array()
        .map(|p| p.iter().map(|p| p["part"].clone()).collect())
        .unwrap_or_default();
    assert_eq!(
        names,
        ["database", "storage", "signing_key", "collector", "disk"]
    );
    // The test database's schema is this release's: `ok`, or `attention` when `SELECT 1` was slow.
    let database = part(&body, "database");
    assert!(
        database["state"] == "ok" || database["reason"] == "slow",
        "{database}"
    );
    assert!(
        database["counts"]["app_pool_max"].as_i64() > Some(0),
        "{database}"
    );
    assert_eq!(body["version"]["release"], RELEASE.to_string());
    assert!(body["version"]["schema_release"].is_string(), "{body}");
    assert_eq!(part(&body, "storage")["state"], "ok", "{body}");
    assert_eq!(part(&body, "signing_key")["reason"], "not_installed");
    assert_eq!(part(&body, "collector")["reason"], "not_running");
    assert!(part(&body, "collector")["fix"].is_string());
    let text = body.to_string();
    assert!(!text.contains("lake-marker-folder"), "{text}");

    let as_other = app(
        &db,
        Caller {
            org_id: org,
            principal_id: other,
        },
        &health,
    )?;
    let (status, body) = get(&as_other).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    Ok(())
}
