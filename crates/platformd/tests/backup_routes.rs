// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backup schedule, the list of backups and "Back up now" over HTTP, with the access decision `serve` uses
//! (`RoleCheck`) and a real Postgres (`KRISHIV_PLATFORM_TEST_DATABASE_URL`), and the `backup` part of the system
//! health.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::system_health::{
    SystemHealth, mount_system_health, system_health_entries,
};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_store::clock::SystemClock;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::backup::db::{KEYS_FINGERPRINT_KEY, Ledger};
use platformd::backup::health::BackupPart;
use platformd::backup::routes::{Backups, entries, mount};
use platformd::backup::targets::BackupSettings;
use serde_json::{Value, json};
use sqlx::PgConnection;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const SCHEDULE: &str = "/api/v1/org/system/backup-schedule";
const BACKUPS: &str = "/api/v1/org/system/backups";
const HEALTH: &str = "/api/v1/org/system/health";

/// An organization with an admin and a principal that is not one, and the routes as each of the two.
struct World {
    db: TestDb,
    /// The database's owner, for what no route may write.
    owner: PgConnection,
    org: Uuid,
    admin: Uuid,
    as_admin: Router,
    as_other: Router,
}

/// What a route answered.
struct Answer {
    status: StatusCode,
    etag: Option<String>,
    body: Value,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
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
        let as_who = |principal_id| {
            app(
                &db,
                Caller {
                    org_id: org,
                    principal_id,
                },
            )
        };
        Ok(Self {
            owner: db.connect_admin().await?,
            as_admin: as_who(admin)?,
            as_other: as_who(other)?,
            db,
            org,
            admin,
        })
    }

    /// The host made the backup keys.
    async fn make_keys(&mut self) -> TestResult {
        sqlx::query("INSERT INTO install_settings (key, value) VALUES ($1, 'f')")
            .bind(KEYS_FINGERPRINT_KEY)
            .execute(&mut self.owner)
            .await?;
        Ok(())
    }

    /// The worker's connection, holding its lock until it is dropped.
    async fn worker(&self) -> Result<Ledger, Box<dyn Error>> {
        let mut ledger = Ledger::connect(&self.db.options(Role::CrossOrg)).await?;
        assert!(ledger.lock().await?);
        Ok(ledger)
    }

    async fn put(&self, etag: Option<&str>, body: &Value) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::put(SCHEDULE).header("content-type", "application/json");
        if let Some(etag) = etag {
            request = request.header("if-match", etag);
        }
        send(&self.as_admin, request.body(Body::from(body.to_string()))?).await
    }

    async fn back_up(&self, key: &str) -> Result<Answer, Box<dyn Error>> {
        let request = Request::post(BACKUPS)
            .header("idempotency-key", key)
            .body(Body::empty())?;
        send(&self.as_admin, request).await
    }

    async fn health(&self) -> Result<Value, Box<dyn Error>> {
        let answer = get(&self.as_admin, HEALTH).await?;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        Ok(answer.body["parts"][0].clone())
    }

    /// The outcomes of the organization's records of `action`, oldest first.
    async fn records(&self, action: &str) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        Ok(sqlx::query_scalar(
            "SELECT outcome FROM org_audit_records WHERE action = $1 ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?)
    }
}

fn app(db: &TestDb, caller: Caller) -> Result<Router, Box<dyn Error>> {
    let mut all = entries();
    all.extend(system_health_entries());
    let table = RouteTable::new(all).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(RoleCheck::new(db.store.clone())))
        .denials(Denials::new(db.store.clone(), Arc::new(SystemClock)))
        .idempotency(Idempotency::new(db.store.clone(), Arc::new(SystemClock)))
        .authenticate(Extension(caller));
    let backups = Backups::new(db.store.clone(), &BackupSettings::default(), true);
    let health = SystemHealth::new("0", "0")
        .part(Arc::new(BackupPart::new(db.store.clone())))
        .keep_for(Duration::ZERO);
    let router = mount_system_health(mount(router, &backups)?, &health)?;
    Ok(router.finish((), FrameConfig::default())?)
}

async fn send(app: &Router, request: Request<Body>) -> Result<Answer, Box<dyn Error>> {
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let etag = response
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok(Answer {
        status,
        etag,
        body: serde_json::from_slice(&bytes)?,
    })
}

async fn get(app: &Router, path: &str) -> Result<Answer, Box<dyn Error>> {
    send(app, Request::get(path).body(Body::empty())?).await
}

/// The error class of a refusal.
fn class(answer: &Answer) -> &Value {
    &answer.body["error"]["class"]
}

fn daily() -> Value {
    json!({"enabled": true, "cron": "0 2 * * *", "timezone": "UTC", "keep": 7, "target": "install"})
}

#[tokio::test]
async fn only_an_org_admin_sees_or_changes_backups() -> TestResult {
    let w = World::new().await?;
    let requests = [
        Request::get(SCHEDULE).body(Body::empty())?,
        Request::put(SCHEDULE)
            .header("content-type", "application/json")
            .header("if-match", "\"1\"")
            .body(Body::from(daily().to_string()))?,
        Request::get(BACKUPS).body(Body::empty())?,
        Request::post(BACKUPS)
            .header("idempotency-key", "k")
            .body(Body::empty())?,
    ];
    for request in requests {
        let what = format!("{} {}", request.method(), request.uri());
        let answer = send(&w.as_other, request).await?;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{what}");
    }
    assert_eq!(w.records("backup_schedule.update").await?, ["denied"]);
    assert_eq!(w.records("backup.create").await?, ["denied"]);
    Ok(())
}

#[tokio::test]
async fn the_schedule_is_replaced_by_who_read_it() -> TestResult {
    let mut w = World::new().await?;
    let first = get(&w.as_admin, SCHEDULE).await?;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(
        first.body,
        json!({"enabled": false, "cron": "0 2 * * *", "timezone": "UTC", "keep": 7, "target": "install",
               "targets": [{"name": "install", "same_machine": true}], "next_at": null, "version": 1})
    );
    let etag = first.etag.ok_or("no ETag")?;

    let blind = w.put(None, &daily()).await?;
    assert_eq!(blind.status, StatusCode::BAD_REQUEST, "{}", blind.body);

    // It is not turned on before the keys are made; it is changed while it is off.
    let early = w.put(Some(&etag), &daily()).await?;
    assert_eq!(early.status, StatusCode::CONFLICT, "{}", early.body);
    assert_eq!(class(&early), "backup_not_set_up");
    let mut off = daily();
    off["enabled"] = json!(false);
    off["keep"] = json!(3);
    let changed = w.put(Some(&etag), &off).await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.body["keep"], 3);
    assert_eq!(changed.body["next_at"], Value::Null);

    w.make_keys().await?;
    let stale = w.put(Some(&etag), &daily()).await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    let etag = changed.etag.ok_or("no ETag")?;
    let on = w.put(Some(&etag), &daily()).await?;
    assert_eq!(on.status, StatusCode::OK, "{}", on.body);
    assert_eq!(on.body["version"], 3);
    // The same again changes nothing: no new version, and (below) no record.
    let same = w.put(on.etag.as_deref(), &daily()).await?;
    assert_eq!(same.status, StatusCode::OK, "{}", same.body);
    assert_eq!((&same.body, &same.etag), (&on.body, &on.etag));
    let next = on.body["next_at"].as_str().ok_or("no next time")?;
    assert!(next.ends_with("T02:00:00Z"), "{next}");

    // The worker is away and the time passes: a change of `keep` leaves the backup due, new times do not.
    sqlx::query("UPDATE backup_schedule SET next_at = '2026-01-01T02:00:00Z'")
        .execute(&mut w.owner)
        .await?;
    let mut fewer = daily();
    fewer["keep"] = json!(2);
    let kept = w.put(on.etag.as_deref(), &fewer).await?;
    assert_eq!(kept.body["next_at"], "2026-01-01T02:00:00Z");
    fewer["cron"] = json!("30 4 * * *");
    let moved = w.put(kept.etag.as_deref(), &fewer).await?;
    let next = moved.body["next_at"].as_str().ok_or("no next time")?;
    assert!(
        next.ends_with("T04:30:00Z") && !next.starts_with("2026-01-01"),
        "{next}"
    );
    let who: Uuid = sqlx::query_scalar("SELECT updated_by FROM backup_schedule")
        .fetch_one(&mut w.owner)
        .await?;
    assert_eq!(who, w.admin);

    assert_eq!(
        w.records("backup_schedule.update").await?,
        [
            "failed", "allowed", "failed", "allowed", "allowed", "allowed"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_schedule_that_cannot_be_used_is_refused() -> TestResult {
    let mut w = World::new().await?;
    w.make_keys().await?;
    let long = "x".repeat(101);
    for (field, value, expected) in [
        ("cron", json!("0 2 * *"), "invalid_schedule"),
        ("cron", json!("0 0 30 2 *"), "invalid_schedule"),
        ("cron", json!("*/30 * * * *"), "invalid_schedule"),
        ("cron", json!("0,59 2 * * *"), "invalid_schedule"),
        ("timezone", json!("Mars/Olympus"), "invalid_schedule"),
        ("timezone", json!(long), "invalid_schedule"),
        ("keep", json!(0), "invalid_schedule"),
        ("keep", json!(91), "invalid_schedule"),
        ("target", json!("elsewhere"), "backup_target_unknown"),
    ] {
        let mut body = daily();
        body[field] = value;
        let answer = w.put(Some("\"1\""), &body).await?;
        assert_eq!(
            answer.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body} {}",
            answer.body
        );
        assert_eq!(class(&answer), expected, "{body}");
    }
    let hourly = json!({"enabled": true, "cron": "0 * * * *", "timezone": "Asia/Kolkata", "keep": 90,
                        "target": "install"});
    let answer = w.put(Some("\"1\""), &hourly).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    Ok(())
}

#[tokio::test]
async fn back_up_now_queues_one_backup() -> TestResult {
    let mut w = World::new().await?;
    let early = w.back_up("a").await?;
    assert_eq!(early.status, StatusCode::CONFLICT, "{}", early.body);
    assert_eq!(class(&early), "backup_not_set_up");
    w.make_keys().await?;
    let alone = w.back_up("b").await?;
    assert_eq!(alone.status, StatusCode::CONFLICT, "{}", alone.body);
    assert_eq!(class(&alone), "backup_not_set_up");

    let _worker = w.worker().await?;
    let made = w.back_up("c").await?;
    assert_eq!(made.status, StatusCode::ACCEPTED, "{}", made.body);
    assert_eq!(made.body["state"], "queued");
    assert_eq!(made.body["trigger"], "manual");
    assert_eq!(made.body["target"], "install");
    let id = made.body["id"].as_str().ok_or("no id")?;
    assert!(id.starts_with("bkp_"), "{id}");

    let again = w.back_up("c").await?;
    assert_eq!(again.status, StatusCode::ACCEPTED, "{}", again.body);
    assert_eq!(again.body, made.body);
    let second = w.back_up("d").await?;
    assert_eq!(second.status, StatusCode::CONFLICT, "{}", second.body);
    assert_eq!(class(&second), "backup_running");
    assert_eq!(second.body["error"]["details"]["backup_id"], id);

    let listed = get(&w.as_admin, BACKUPS).await?;
    assert_eq!(listed.body["items"], json!([made.body]));
    assert_eq!(
        w.records("backup.create").await?,
        ["failed", "failed", "allowed", "failed"]
    );
    Ok(())
}

#[tokio::test]
async fn the_list_has_the_newest_first_in_pages() -> TestResult {
    let mut w = World::new().await?;
    // Two of them were asked for at the same time.
    sqlx::query(
        "INSERT INTO backups (id, state, trigger, target, requested_at, started_at, finished_at, reason) \
         SELECT gen_random_uuid(), 'failed', 'schedule', 'install', at, at, at, 'timeout' \
         FROM unnest(ARRAY['2026-01-01', '2026-01-02', '2026-01-02', '2026-01-03']::timestamptz[]) at",
    )
    .execute(&mut w.owner)
    .await?;
    let whole = get(&w.as_admin, BACKUPS).await?.body;
    let whole = whole["items"].as_array().ok_or("no items")?.clone();
    assert_eq!(whole.len(), 4);
    assert_eq!(whole[0]["requested_at"], "2026-01-03T00:00:00.000000Z");
    assert_eq!(whole[0]["reason"], "timeout");

    let mut paged = Vec::new();
    let mut path = format!("{BACKUPS}?page_size=1");
    loop {
        let page = get(&w.as_admin, &path).await?;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        paged.extend(page.body["items"].as_array().ok_or("no items")?.clone());
        let Some(token) = page.body["next_page_token"].as_str() else {
            break;
        };
        assert!(paged.len() < 5, "the pages do not end");
        path = format!("{BACKUPS}?page_size=1&page_token={token}");
    }
    assert_eq!(paged, whole);

    let bad = get(&w.as_admin, &format!("{BACKUPS}?page_token=made-up")).await?;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.body);
    Ok(())
}

#[tokio::test]
async fn the_health_says_what_keeps_backups_from_being_taken() -> TestResult {
    let mut w = World::new().await?;
    let part = w.health().await?;
    assert_eq!(part["part"], "backup");
    assert_eq!(part["state"], "unavailable");
    assert_eq!(part["reason"], "not_configured");
    w.make_keys().await?;
    assert_eq!(w.health().await?["reason"], "not_running");
    let _worker = w.worker().await?;
    let part = w.health().await?;
    assert_eq!(part["state"], "ok", "{part}");

    // On since a week, and none was taken.
    sqlx::query(
        "UPDATE backup_schedule SET enabled = true, next_at = now(), updated_at = now() - interval '7 days'",
    )
    .execute(&mut w.owner)
    .await?;
    assert_eq!(w.health().await?["reason"], "overdue");
    sqlx::query(
        "INSERT INTO backups (id, state, trigger, target, requested_at, started_at, finished_at, reason) \
         VALUES (gen_random_uuid(), 'failed', 'schedule', 'install', now(), now(), now(), 'dump_failed')",
    )
    .execute(&mut w.owner)
    .await?;
    assert_eq!(w.health().await?["reason"], "failures");
    Ok(())
}
