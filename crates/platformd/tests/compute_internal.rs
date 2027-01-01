// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute-internal listener's router (J6-E4; Postgres): a refused or missing token is `401` with its cause
//! logged, not answered; a verified member token reaches the act-as check and the catalog; nothing else but
//! `access:check` (`tests/access_check.rs`) is served.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request as HttpRequest, StatusCode, header};
use krishiv_platform_api::internal::{COMPUTE_INTERNAL_AUDIENCE, VerifyToken};
use krishiv_platform_api::{ErrorLine, ErrorLog, FrameConfig};
use krishiv_platform_catalog::api::browse::compute::ForeignReads;
use krishiv_platform_catalog::iceberg::commit::route::{CommitFacts, Commits, TableFiles};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_store::TenantTx;
use platformd::compute_internal::{
    FOREIGN_ROOT, ICEBERG_ROOT, METRIC_VIEWS_ROOT, NoVerifier, router, router_committing,
    router_with_foreign,
};
use platformd::connection_secrets::RootConnectionSecrets;
use platformd::managed::StorageRoot;
use platformd::trash::browse_routes;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

/// The engine client's act-as header (`act_as::ACT_AS_USER`).
const ACT_AS_USER: &str = "x-krishiv-act-as-user";

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// No test here reads a table's files through the browse routes.
struct NoFiles;

impl Commits for NoFiles {
    fn recheck(&self, _: Uuid, _: &Committer) -> Arc<dyn Recheck> {
        unreachable!("nothing is committed")
    }
    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        unreachable!("nothing is committed")
    }
    fn files(&self, _: Uuid, _: &Committer, _: &TableRow) -> Arc<dyn TableFiles> {
        unreachable!("no table has a file")
    }
    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        unreachable!("no table is made")
    }
}

/// One organization, workspace `w`, person `asha`, compute `c1`, and asha's statements on members in the given
/// states (as `act_as`'s unit tests make it).
struct World {
    db: krishiv_platform_testkit::TestDb,
    org: Uuid,
    ws: Uuid,
    asha: Uuid,
    member: Uuid,
}

async fn world(states: &[(&str, Uuid)]) -> Result<World, Box<dyn std::error::Error>> {
    let db = krishiv_platform_testkit::TestDb::new().await?;
    let (org, ws, asha, compute) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'a', 'a', 'a@x', 'a@x')",
    )
    .bind(org)
    .bind(asha)
    .execute(&mut *tx)
    .await?;
    let label = format!("l{}", ws.simple());
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by, idle_timeout) \
         VALUES ($1, $2, $3, 'C1', 'c1', 'caaaaaaaaaaaaaaaaaaaaaaaab', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4, 1800)",
    )
    .bind(org)
    .bind(ws)
    .bind(compute)
    .bind(asha)
    .execute(&mut *tx)
    .await?;
    for (n, (state, member)) in states.iter().enumerate() {
        sqlx::query(
            "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, \
             member_id, session_id, operation_id, idempotency_key, request_hash, state, error_class, \
             submitted_at, finished_at, expires_at) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'console', $4, $5, gen_random_uuid(), gen_random_uuid(), \
             $6, sha256('r'::bytea), $7, CASE WHEN $7 = 'failed' THEN 'X' END, now(), \
             CASE WHEN $7 IN ('pending', 'running') THEN NULL ELSE now() END, now() + interval '1 hour')",
        )
        .bind(org)
        .bind(ws)
        .bind(asha)
        .bind(compute)
        .bind(member)
        .bind(format!("k{n}"))
        .bind(*state)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        asha,
        member: states.first().map_or_else(Uuid::new_v4, |s| s.1),
    })
}

/// Gives the claims of a `compute` token of the world's member for the token text `good`, refuses the rest.
#[derive(Clone)]
struct Fixed {
    claims: Value,
}

impl VerifyToken for Fixed {
    fn verify(&self, token: &str) -> Result<Value, String> {
        (token == "good")
            .then(|| self.claims.clone())
            .ok_or_else(|| "not the test's token".to_owned())
    }
}

fn fixed(w: &World, kind: &str) -> Fixed {
    Fixed {
        claims: json!({
            "aud": COMPUTE_INTERNAL_AUDIENCE,
            "kind": kind,
            "member_id": w.member,
            "workspace_id": w.ws,
            "org_id": w.org,
        }),
    }
}

async fn call(
    app: &Router,
    token: Option<&str>,
    principal: Option<Uuid>,
) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
    let mut request =
        HttpRequest::builder().uri(format!("{ICEBERG_ROOT}/v1/config?warehouse=w/main"));
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(principal) = principal {
        request = request.header(ACT_AS_USER, principal.to_string());
    }
    let response = app.clone().oneshot(request.body(Body::empty())?).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 16).await?;
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)?
    };
    Ok((status, body))
}

/// With the stand-in verifier the listener is closed: no token and any token are `401` in the specification's
/// body, with the frame's support id; the refusal's cause is logged under that id and is not in the body.
#[tokio::test]
async fn the_stand_in_verifier_refuses_every_token_and_logs_why() -> TestResult {
    let w = world(&[("running", Uuid::new_v4())]).await?;
    let lines: Arc<Mutex<Vec<ErrorLine>>> = Arc::default();
    let kept = Arc::clone(&lines);
    let frame = FrameConfig {
        error_log: ErrorLog::new(move |line| {
            if let Ok(mut lines) = kept.lock() {
                lines.push(line.clone());
            }
        }),
        ..FrameConfig::default()
    };
    let app = router(&w.db.store, NoVerifier, frame, None, Arc::default())?;
    for (token, cause) in [
        (None, "no internal token"),
        (Some("good"), "the token was refused"),
    ] {
        let (status, body) = call(&app, token, Some(w.asha)).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}: {body}");
        assert_eq!(body["error"]["type"], "NotAuthorizedException", "{body}");
        let support_id = body["error"]["support_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("a support id: {body}"))?
            .to_owned();
        assert!(
            !body.to_string().contains(cause),
            "the cause is not answered: {body}"
        );
        let logged = lines.lock().map_err(|_| "the log")?.iter().any(|l| {
            l.support_id == support_id && l.status == 401 && l.cause.as_str().contains(cause)
        });
        assert!(logged, "{token:?}: the cause `{cause}` under {support_id}");
    }
    Ok(())
}

/// A verified member token reaches the act-as check: refused without an open statement of the named
/// principal, admitted with one (then asha's absent catalog `main` is `404`); a refused token and a collector's
/// token never reach the catalog.
#[tokio::test]
async fn a_verified_compute_token_reaches_the_catalog_as_the_statements_owner() -> TestResult {
    let w = world(&[("running", Uuid::new_v4())]).await?;
    let app = router(
        &w.db.store,
        fixed(&w, "compute"),
        FrameConfig::default(),
        None,
        Arc::default(),
    )?;
    let (status, body) = call(&app, Some("good"), Some(w.asha)).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = call(&app, Some("good"), Some(Uuid::new_v4())).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        body["error"]["krishiv_error_class"], "KRISHIV_CATALOG_PRINCIPAL_REQUIRED",
        "{body}"
    );
    let (status, body) = call(&app, Some("good"), None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = call(&app, Some("bad"), Some(w.asha)).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    let collector = router(
        &w.db.store,
        fixed(&w, "collector"),
        FrameConfig::default(),
        None,
        Arc::default(),
    )?;
    let (status, body) = call(&collector, Some("good"), Some(w.asha)).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    Ok(())
}

/// Records ingest is on the listener, for a collector's token only: the member is the token's, and a compute
/// token is refused.
#[tokio::test]
async fn records_ingest_takes_a_collectors_batch_and_no_compute_token() -> TestResult {
    let w = world(&[("running", Uuid::new_v4())]).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
                                      accepts_new, address) \
         SELECT org_id, workspace_id, $1, id, 'small', 'running', 'start', true, '127.0.0.1:15003' FROM computes",
    )
    .bind(w.member)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let batch = json!({
        "records": [], "through": {"generation": 1, "line": 0}, "final": false,
    });
    for (kind, expected) in [
        ("collector", StatusCode::OK),
        ("compute", StatusCode::FORBIDDEN),
    ] {
        let app = router(
            &w.db.store,
            fixed(&w, kind),
            FrameConfig::default(),
            None,
            Arc::default(),
        )?;
        let request = HttpRequest::builder()
            .method("POST")
            .uri("/internal/compute/v1/records:ingest")
            .header(header::AUTHORIZATION, "Bearer good")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(batch.to_string()))?;
        let response = app.oneshot(request).await?;
        let status = response.status();
        let body = to_bytes(response.into_body(), 1 << 16).await?;
        assert_eq!(
            status,
            expected,
            "{kind}: {}",
            String::from_utf8_lossy(&body)
        );
    }
    Ok(())
}

/// Posts `body` to `path` below the foreign catalogs' root.
async fn foreign_call(
    app: &Router,
    token: &str,
    principal: Uuid,
    path: &str,
    body: &Value,
) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
    let request = HttpRequest::builder()
        .method("POST")
        .uri(format!("{FOREIGN_ROOT}/{path}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(ACT_AS_USER, principal.to_string())
        .body(Body::from(body.to_string()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 16).await?;
    Ok((status, serde_json::from_slice(&body)?))
}

/// An engine gets a session for a principal with an open statement on it only, and tells a session's end after the
/// statement ended too. Every refusal is in the routes' flat body.
#[tokio::test]
async fn a_foreign_read_needs_an_open_statement_and_its_end_does_not() -> TestResult {
    for state in ["running", "succeeded"] {
        let w = world(&[(state, Uuid::new_v4())]).await?;
        let browse = browse_routes(w.db.store.clone(), Arc::new(NoFiles));
        let foreign = ForeignReads::new(browse, Arc::new(RootConnectionSecrets::new(None)));
        let app = router_with_foreign(
            &w.db.store,
            fixed(&w, "compute"),
            FrameConfig::default(),
            foreign,
        )?;
        let (reads, read) = ("w/crm/reads", Uuid::new_v4());
        let wants = json!({"read_id": read, "schema": "public", "table": "orders"});
        let (status, body) = foreign_call(&app, "good", w.asha, reads, &wants).await?;
        // With an open statement the catalog is asked for, which is not there.
        let (expected, code) = if state == "running" {
            (StatusCode::NOT_FOUND, "not_found")
        } else {
            (StatusCode::FORBIDDEN, "permission_denied")
        };
        assert_eq!(status, expected, "{state}: {body}");
        assert_eq!(body["code"], code, "{state}: {body}");

        let finish = format!("{reads}/{read}:finish");
        let done = json!({"outcome": "done"});
        let (status, body) = foreign_call(&app, "good", w.asha, &finish, &done).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{state}: {body}");

        let (status, body) = foreign_call(&app, "bad", w.asha, reads, &wants).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{state}: {body}");
        assert_eq!(body["code"], "unauthenticated", "{state}: {body}");
    }
    Ok(())
}

/// Only the root is served: another path of the listener is `404`, and a path that only starts like the root
/// is not the catalog's.
#[tokio::test]
async fn nothing_outside_the_root_is_served() -> TestResult {
    let w = world(&[]).await?;
    let app = router(
        &w.db.store,
        fixed(&w, "compute"),
        FrameConfig::default(),
        None,
        Arc::default(),
    )?;
    for path in [
        "/internal/compute/v1/icebergs/v1/config",
        "/internal/v1/mcp/statements",
        "/iceberg/v1/config",
        "/api/v1/version",
    ] {
        let request = HttpRequest::builder()
            .uri(path)
            .header(header::AUTHORIZATION, "Bearer good")
            .body(Body::empty())?;
        let response = app.clone().oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    Ok(())
}

/// The production verifier end to end: the key set refuses the member's own token until the signer's key is
/// published and loaded from `signing_keys` (`PlatformKeys::run_every`); then the token reaches the act-as check as
/// the stand-in's does, and another install's token or a forged one is still `401`.
#[tokio::test]
async fn the_platform_key_set_admits_the_signers_member_token_once_published() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use krishiv_platform_identity::signer::{PLATFORM_ISSUER, Signer};
    use krishiv_platform_identity::verifier::PlatformKeys;

    let w = world(&[("running", Uuid::new_v4())]).await?;
    let owner_only = |dir: &std::path::Path| -> std::io::Result<()> {
        std::fs::create_dir(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    };
    let dir = std::env::temp_dir().join(format!("krishiv-ci-keys-{}", Uuid::new_v4()));
    owner_only(&dir)?;
    // Removed however the test ends.
    struct Gone(std::path::PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _gone = Gone(dir.clone());
    let (signer, _) = Signer::load_or_create(&dir, SystemTime::now())?;
    let token = signer.compute_internal_token(w.org, w.ws, w.member, SystemTime::now())?;

    let keys = PlatformKeys::new();
    let app = router(
        &w.db.store,
        keys.clone(),
        FrameConfig::default(),
        None,
        Arc::default(),
    )?;
    let loader = tokio::spawn(keys.clone().run_every(
        w.db.store.clone(),
        Duration::from_secs(3600),
        Duration::from_millis(200),
        |_| {},
    ));
    let (status, body) = call(&app, Some(&token), Some(w.asha)).await?;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "not published yet: {body}"
    );

    // Published as a start does, then loaded on request.
    let not_before = signer
        .not_before()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let mut tx = w.db.store.cross_organization().await?;
    sqlx::query(
        "SELECT signing_key_publish_current($1, $2, $3, to_timestamp($4::double precision))",
    )
    .bind(PLATFORM_ISSUER)
    .bind(signer.kid())
    .bind(signer.public_key())
    .bind(not_before)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    keys.reload_soon();
    let mut admitted = false;
    for _ in 0..100 {
        if call(&app, Some(&token), Some(w.asha)).await?.0 == StatusCode::NOT_FOUND {
            admitted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    loader.abort();
    assert!(
        admitted,
        "the loader reloads on request; then admitted, catalog absent"
    );
    let (status, body) = call(&app, Some(&token), Some(Uuid::new_v4())).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let other_dir = dir.join("other");
    owner_only(&other_dir)?;
    let (other, _) = Signer::load_or_create(&other_dir, SystemTime::now())?;
    let foreign = other.compute_internal_token(w.org, w.ws, w.member, SystemTime::now())?;
    let (status, body) = call(&app, Some(&foreign), Some(w.asha)).await?;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "another install's key: {body}"
    );
    let (head, rest) = token.split_once('.').ok_or("parts")?;
    let (_, signature) = rest.split_once('.').ok_or("parts")?;
    let forged = format!("{head}.e30.{signature}");
    let (status, body) = call(&app, Some(&forged), Some(w.asha)).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "forged claims: {body}");
    Ok(())
}

/// One metric view request as `principal`.
async fn metric(
    app: &Router,
    w: &World,
    principal: Uuid,
    method: &str,
    name: &str,
    body: Option<Value>,
) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
    let verb = if method == "GET" { ":load" } else { "" };
    let request = HttpRequest::builder()
        .method(method)
        .uri(format!(
            "{METRIC_VIEWS_ROOT}/{}/metric-views{verb}?catalog=main&schema=sales&name={name}",
            w.ws
        ))
        .header(header::AUTHORIZATION, "Bearer good")
        .header(ACT_AS_USER, principal.to_string())
        .header(header::CONTENT_TYPE, "application/json");
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let response = app.clone().oneshot(request.body(body)?).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)?
    };
    Ok((status, body))
}

fn definition(statement: Uuid) -> Value {
    json!({
        "yaml": "version: 0.1\nsecret_expression", "spec_version": "0.1",
        "source_type": "asset", "source_text": "main.sales.orders", "sources": [],
        "resolved_in": {"catalog": "main", "schema": "sales"},
        "fields": {"dimensions": [{"name": "day", "expr": "d"}],
                   "measures": [{"name": "total", "expr": "sum(secret_column)"}]},
        "schema_json": {"type": "struct", "fields": [{"id": 1}, {"id": 2}]},
        "statement_id": statement,
    })
}

/// A world with a managed catalog `main`, a schema `sales` and a second member bob, who holds no grant.
struct MetricWorld {
    w: World,
    app: Router,
    bob: Uuid,
    catalog: Uuid,
    schema: Uuid,
}

async fn metric_world() -> Result<MetricWorld, Box<dyn std::error::Error>> {
    let w = world(&[("running", Uuid::new_v4())]).await?;
    let bob = Uuid::new_v4();
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'b', 'b', 'b@x', 'b@x')",
    )
    .bind(w.org)
    .bind(bob)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (catalog, schema) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE workspaces SET state = 'active' WHERE org_id = $1 AND id = $2")
        .bind(w.org)
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE console_statements SET writes = true \
         WHERE org_id = $1 AND workspace_id = $2 AND idempotency_key = 'k0'",
    )
    .bind(w.org)
    .bind(w.ws)
    .execute(&mut *tx)
    .await?;
    for member in [w.asha, bob] {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(member)
        .bind(w.asha)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
         VALUES ($1, $2, $3, 'main', 'main', 'managed', 'workspace', $4, $4)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(catalog)
    .bind(w.asha)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, $3, $4, 'sales', 'sales', $5, $5)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(schema)
    .bind(catalog)
    .bind(w.asha)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let folder = std::env::temp_dir().join(format!("krishiv-metric-{}", Uuid::new_v4()));
    let root = StorageRoot::parse(&format!("file://{}", folder.display()))?;
    root.prepare()?;
    let app = router_committing(
        &w.db.store,
        fixed(&w, "compute"),
        FrameConfig::default(),
        &root,
    )?;

    Ok(MetricWorld {
        w,
        app,
        bob,
        catalog,
        schema,
    })
}

/// Create, retry, replace, load and drop by name; a caller without grants sees nothing of the view, and the audit
/// record holds counts and no expression.
#[tokio::test]
async fn a_metric_view_is_written_loaded_and_dropped_by_name() -> TestResult {
    let MetricWorld {
        w,
        app,
        bob,
        catalog,
        schema,
    } = metric_world().await?;

    let statement = Uuid::new_v4();
    let create = definition(statement);
    let (status, made) = metric(&app, &w, w.asha, "PUT", "revenue", Some(create.clone())).await?;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["version"], 1);
    let (status, again) = metric(&app, &w, w.asha, "PUT", "revenue", Some(create.clone())).await?;
    assert_eq!((status, &again), (StatusCode::OK, &made));
    let (status, taken) = metric(
        &app,
        &w,
        w.asha,
        "PUT",
        "revenue",
        Some(definition(Uuid::new_v4())),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{taken}");
    assert_eq!(taken["error"]["details"]["existing_kind"], "metric_view");
    let mut quiet = definition(Uuid::new_v4());
    quiet["if_not_exists"] = json!(true);
    let (status, kept) = metric(&app, &w, w.asha, "PUT", "revenue", Some(quiet)).await?;
    assert_eq!((status, kept), (StatusCode::OK, json!({"created": false})));
    let mut bad_quiet = definition(Uuid::new_v4());
    bad_quiet["if_not_exists"] = json!(true);
    bad_quiet["schema_json"]["fields"] = json!([{"id": 1}]);
    let (status, refused) = metric(&app, &w, w.asha, "PUT", "revenue", Some(bad_quiet)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    for (field, value) in [
        ("spec_version", json!("9")),
        (
            "sources",
            json!([{"catalog": "main", "schema": "sales", "name": "nothing"}]),
        ),
    ] {
        let mut bad_quiet = definition(Uuid::new_v4());
        bad_quiet["if_not_exists"] = json!(true);
        bad_quiet[field] = value;
        let (status, refused) = metric(&app, &w, w.asha, "PUT", "revenue", Some(bad_quiet)).await?;
        let expected = if field == "sources" {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::BAD_REQUEST
        };
        assert_eq!(status, expected, "{field}: {refused}");
    }
    let mut short = definition(Uuid::new_v4());
    short["schema_json"]["fields"] = json!([{"id": 1}]);
    let (status, refused) = metric(&app, &w, w.asha, "PUT", "other", Some(short)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let mut unseen = definition(Uuid::new_v4());
    unseen["sources"] = json!([{"catalog": "main", "schema": "sales", "name": "nothing"}]);
    let (status, refused) = metric(&app, &w, w.asha, "PUT", "other", Some(unseen)).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");

    let mut replace = definition(Uuid::new_v4());
    replace["or_replace"] = json!(true);
    replace["if_version"] = json!(7);
    let (status, moved) = metric(&app, &w, w.asha, "PUT", "revenue", Some(replace.clone())).await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{moved}");
    replace["if_version"] = json!(1);
    replace["yaml"] = json!("version: 0.1\nsecret_second");
    let (status, next) = metric(&app, &w, w.asha, "PUT", "revenue", Some(replace.clone())).await?;
    assert_eq!(status, StatusCode::OK, "{next}");
    assert_eq!((&next["id"], &next["version"]), (&made["id"], &json!(2)));
    let (status, loaded) = metric(&app, &w, w.asha, "GET", "revenue", None).await?;
    assert_eq!(status, StatusCode::OK, "{loaded}");
    assert_eq!(loaded["yaml"], replace["yaml"]);
    // A retry of the earlier statement answers and writes nothing over the later one.
    let (status, retried) =
        metric(&app, &w, w.asha, "PUT", "revenue", Some(create.clone())).await?;
    assert_eq!((status, &retried), (StatusCode::OK, &next));
    let (_, kept) = metric(&app, &w, w.asha, "GET", "revenue", None).await?;
    assert_eq!(kept["yaml"], replace["yaml"]);
    assert_eq!(loaded["schema_json"], create["schema_json"]);

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let records: String = sqlx::query_scalar(
        "SELECT coalesce(string_agg(a::text, ' '), '') FROM audit_records a \
             WHERE a.org_id = $1 AND a.workspace_id = $2",
    )
    .bind(w.org)
    .bind(w.ws)
    .fetch_one(&mut *tx)
    .await?;
    assert!(records.contains("dimensions"), "{records}");
    assert!(!records.contains("secret_"), "{records}");
    sqlx::query("UPDATE console_statements SET owner_principal = $1 WHERE org_id = $2 AND workspace_id = $3")
        .bind(bob)
        .bind(w.org)
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for method in ["GET", "DELETE"] {
        let (status, hidden) = metric(&app, &w, bob, method, "revenue", None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {hidden}");
    }

    // `WRITE` shows bob the metric view and neither reads nor manages it: each refusal is recorded.
    let denied = "SELECT count(*) FROM audit_records a \
                  WHERE a.org_id = $1 AND a.workspace_id = $2 AND a::text LIKE '%denied%'";
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let id = made["id"].as_str().ok_or("an id")?.to_owned();
    for (verb, on, object) in [
        ("USE", "catalog", catalog.to_string()),
        ("USE", "schema", schema.to_string()),
        ("WRITE", "metric_view", id),
    ] {
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
             granted_by) VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, '', $6, $7)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(on)
        .bind(object)
        .bind(verb)
        .bind(bob)
        .bind(w.asha)
        .execute(&mut *tx)
        .await?;
    }
    let before: i64 = sqlx::query_scalar(denied)
        .bind(w.org)
        .bind(w.ws)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut theirs = definition(Uuid::new_v4());
    theirs["or_replace"] = json!(true);
    // The last two repeat asha's statements, an earlier one and the current one: a retry needs the write's rights too.
    for (method, body) in [
        ("GET", None),
        ("PUT", Some(theirs)),
        ("DELETE", None),
        ("PUT", Some(create.clone())),
        ("PUT", Some(replace.clone())),
    ] {
        let (status, refused) = metric(&app, &w, bob, method, "revenue", body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {refused}");
        assert!(!refused.to_string().contains("secret_"), "{refused}");
    }
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let after: i64 = sqlx::query_scalar(denied)
        .bind(w.org)
        .bind(w.ws)
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(after, before + 5);
    sqlx::query("UPDATE console_statements SET owner_principal = $1 WHERE org_id = $2 AND workspace_id = $3")
        .bind(w.asha)
        .bind(w.org)
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let (status, gone) = metric(&app, &w, w.asha, "DELETE", "revenue", None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{gone}");
    let (status, gone) = metric(&app, &w, w.asha, "GET", "revenue", None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{gone}");

    // A statement that only reads may not write one, and the refusal is recorded.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let before: i64 = sqlx::query_scalar(denied)
        .bind(w.org)
        .bind(w.ws)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE console_statements SET writes = false WHERE org_id = $1 AND workspace_id = $2",
    )
    .bind(w.org)
    .bind(w.ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let body = definition(Uuid::new_v4());
    let (status, refused) = metric(&app, &w, w.asha, "PUT", "readonly", Some(body)).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let after: i64 = sqlx::query_scalar(denied)
        .bind(w.org)
        .bind(w.ws)
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(after, before + 1);
    tx.commit().await?;

    // The member's token is for its own workspace: another one is absent.
    let other = World {
        ws: Uuid::new_v4(),
        ..w
    };
    let (status, absent) = metric(&app, &other, other.asha, "GET", "revenue", None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{absent}");
    Ok(())
}

/// Grants one verb on one object of the world's workspace.
async fn grant(m: &MetricWorld, on: &str, object: Uuid, verb: &str, kind: &str) -> TestResult {
    let mut tx = m.w.db.store.workspace(m.w.org, m.w.ws).await?;
    sqlx::query(
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
         granted_by) VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, $7, $8)",
    )
    .bind(m.w.org)
    .bind(m.w.ws)
    .bind(on)
    .bind(object.to_string())
    .bind(verb)
    .bind(kind)
    .bind(m.bob)
    .bind(m.w.asha)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Runs one statement in the workspace, with the schema's id as `$1`, the organization as `$2` and the workspace
/// as `$3`.
async fn change(m: &MetricWorld, sql: &'static str) -> TestResult {
    let mut tx = m.w.db.store.workspace(m.w.org, m.w.ws).await?;
    sqlx::query(sql)
        .bind(m.schema)
        .bind(m.w.org)
        .bind(m.w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// A write is refused for its rights, its catalog, its sources and its texts before it stores anything, and a name's
/// holder is told only to a caller who may create there.
#[tokio::test]
async fn a_metric_view_write_is_checked_before_it_answers() -> TestResult {
    let m = metric_world().await?;
    let MetricWorld { w, app, bob, .. } = &m;
    let (bob, asha) = (*bob, w.asha);
    let (status, made) = metric(
        app,
        w,
        asha,
        "PUT",
        "revenue",
        Some(definition(Uuid::new_v4())),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{made}");

    let mut free = definition(Uuid::new_v4());
    free["or_replace"] = json!(true);
    free["if_version"] = json!(1);
    let (status, moved) = metric(app, w, asha, "PUT", "nothing", Some(free)).await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{moved}");

    // A metric view is no source, of another one or of itself.
    for name in ["second", "revenue"] {
        let mut of_metric = definition(Uuid::new_v4());
        of_metric["or_replace"] = json!(true);
        of_metric["sources"] = json!([{"catalog": "main", "schema": "sales", "name": "revenue"}]);
        let (status, refused) = metric(app, w, asha, "PUT", name, Some(of_metric)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name} {refused}");
    }

    for (field, value) in [
        ("comment", json!("c".repeat(4_001))),
        ("comment", json!("a\u{0}b")),
        ("yaml", json!("a\u{0}b")),
        ("properties", json!({"a": ["b\u{0}"]})),
    ] {
        let mut bad = definition(Uuid::new_v4());
        bad[field] = value;
        let (status, refused) = metric(app, w, asha, "PUT", "other", Some(bad)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field} {refused}");
    }

    // A name a view holds.
    change(
        &m,
        "WITH o AS (INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, \
         owner_id, created_by) SELECT org_id, workspace_id, gen_random_uuid(), id, 'view', 'relation', 'daily', \
         'daily', owner_id, owner_id FROM schemas WHERE org_id = $2 AND workspace_id = $3 AND id = $1 RETURNING org_id, workspace_id, id, owner_id) \
         INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) \
         SELECT org_id, workspace_id, id, '{\"spark\": \"SELECT 1\"}', owner_id FROM o",
    )
    .await?;
    let mut over = definition(Uuid::new_v4());
    over["or_replace"] = json!(true);
    let (status, taken) = metric(app, w, asha, "PUT", "daily", Some(over)).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{taken}");
    assert_eq!(taken["error"]["details"]["existing_kind"], "view");

    // Bob uses the schema and may not create in it: a taken name and a free one answer alike.
    // The statement is now bob's.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE console_statements SET owner_principal = $1 WHERE org_id = $2 AND workspace_id = $3")
        .bind(bob)
        .bind(w.org)
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    grant(&m, "catalog", m.catalog, "USE", "").await?;
    grant(&m, "schema", m.schema, "USE", "").await?;
    for (name, or_replace) in [("revenue", false), ("revenue", true), ("free", false)] {
        let mut theirs = definition(Uuid::new_v4());
        theirs["or_replace"] = json!(or_replace);
        let (status, refused) = metric(app, w, bob, "PUT", name, Some(theirs)).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{name} {refused}");
    }
    // With `CREATE` he is told the name is taken, and not by what he cannot see.
    grant(&m, "schema", m.schema, "CREATE", "view").await?;
    let (status, taken) = metric(
        app,
        w,
        bob,
        "PUT",
        "revenue",
        Some(definition(Uuid::new_v4())),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{taken}");
    assert_eq!(taken["error"]["details"]["existing_kind"], Value::Null);
    // His first create with `or_replace` needs only that `CREATE`; its retry finds the view, which he owns.
    let mut own = definition(Uuid::new_v4());
    own["or_replace"] = json!(true);
    let (status, made) = metric(app, w, bob, "PUT", "his", Some(own.clone())).await?;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["version"], 1);
    let (status, again) = metric(app, w, bob, "PUT", "his", Some(own)).await?;
    assert_eq!((status, again), (StatusCode::OK, made));
    Ok(())
}

/// Bob, who may create in the schema, next to `revenue`, asha's metric view that he does not see. The statement is
/// his.
async fn beside_a_hidden_one() -> Result<(MetricWorld, Uuid), Box<dyn std::error::Error>> {
    let m = metric_world().await?;
    let create = definition(Uuid::new_v4());
    let (status, made) = metric(&m.app, &m.w, m.w.asha, "PUT", "revenue", Some(create)).await?;
    assert_eq!(status, StatusCode::OK, "{made}");
    let id = made["id"].as_str().ok_or("an id")?.parse()?;
    let mut tx = m.w.db.store.workspace(m.w.org, m.w.ws).await?;
    sqlx::query("UPDATE console_statements SET owner_principal = $1 WHERE org_id = $2 AND workspace_id = $3")
        .bind(m.bob)
        .bind(m.w.org)
        .bind(m.w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    grant(&m, "catalog", m.catalog, "USE", "").await?;
    grant(&m, "schema", m.schema, "USE", "").await?;
    grant(&m, "schema", m.schema, "CREATE", "view").await?;
    Ok((m, id))
}

/// The answer to bob's write of `name`, without the name and the call's own id.
async fn answered(
    m: &MetricWorld,
    name: &str,
    body: &Value,
) -> Result<(StatusCode, String), Box<dyn std::error::Error>> {
    let (status, mut answer) = metric(&m.app, &m.w, m.bob, "PUT", name, Some(body.clone())).await?;
    if let Some(error) = answer["error"].as_object_mut() {
        error.remove("support_id");
    }
    Ok((status, answer.to_string().replace(name, "NAME")))
}

/// A request that no name would take answers alike for a free name and for one that an object the caller does not see
/// holds.
#[tokio::test]
async fn a_metric_view_write_is_refused_alike_for_a_free_and_an_unseen_name() -> TestResult {
    let (m, _) = beside_a_hidden_one().await?;
    // Short as sent, and over the limit with the spaces of the stored form.
    let long = json!({"l": vec![1; 30_000]});
    for (field, value, expected) in [
        ("spec_version", json!("9"), StatusCode::BAD_REQUEST),
        ("yaml", json!("a\u{0}b"), StatusCode::BAD_REQUEST),
        ("fields", json!({}), StatusCode::BAD_REQUEST),
        ("properties", long, StatusCode::BAD_REQUEST),
        (
            "sources",
            json!([{"catalog": "main", "schema": "sales", "name": "nothing"}]),
            StatusCode::NOT_FOUND,
        ),
    ] {
        for flag in ["or_replace", "if_not_exists", "comment"] {
            let mut bad = definition(Uuid::new_v4());
            bad[flag] = if flag == "comment" {
                json!("c")
            } else {
                json!(true)
            };
            bad[field] = value.clone();
            let free = answered(&m, "free", &bad).await?;
            assert_eq!(free.0, expected, "{field} {flag} {}", free.1);
            assert_eq!(answered(&m, "revenue", &bad).await?, free, "{field} {flag}");
        }
    }

    // A reserved name is refused as one, whether or not an object has it.
    change(
        &m,
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
         created_by) SELECT org_id, workspace_id, gen_random_uuid(), id, 'table', 'relation', '__held', '__held', \
         owner_id, owner_id FROM schemas WHERE org_id = $2 AND workspace_id = $3 AND id = $1",
    )
    .await?;
    let good = definition(Uuid::new_v4());
    let free = answered(&m, "__free", &good).await?;
    assert_eq!(free.0, StatusCode::BAD_REQUEST, "{}", free.1);
    assert_eq!(answered(&m, "__held", &good).await?, free);

    // So does a catalog that takes no metric views.
    change(
        &m,
        "UPDATE catalogs SET kind = 'shared_in', role = NULL WHERE org_id = $2 AND workspace_id = $3 \
         AND id = (SELECT catalog_id FROM schemas WHERE org_id = $2 AND workspace_id = $3 AND id = $1)",
    )
    .await?;
    let free = answered(&m, "free", &good).await?;
    assert_eq!(free.0, StatusCode::NOT_IMPLEMENTED, "{}", free.1);
    assert_eq!(answered(&m, "revenue", &good).await?, free);
    Ok(())
}

/// `if_version` names a version the caller has seen: a free name and one that an object the caller does not see holds
/// have none.
#[tokio::test]
async fn a_metric_view_version_is_of_one_the_caller_sees() -> TestResult {
    let (m, _) = beside_a_hidden_one().await?;
    for flags in [vec![], vec!["if_not_exists"], vec!["or_replace"]] {
        // The hidden one's version, and another.
        for version in [1, 7] {
            let mut body = definition(Uuid::new_v4());
            body["if_version"] = json!(version);
            for flag in &flags {
                body[*flag] = json!(true);
            }
            let free = answered(&m, "free", &body).await?;
            assert_eq!(
                free.0,
                StatusCode::PRECONDITION_FAILED,
                "{flags:?} {}",
                free.1
            );
            assert_eq!(answered(&m, "revenue", &body).await?, free, "{flags:?}");
        }
    }
    Ok(())
}

/// A load or a drop of a metric view the caller does not see is absent and recorded; that of a free name is absent and
/// leaves no record. A load waits for no writer.
#[tokio::test]
async fn an_unseen_metric_view_is_absent_and_its_refusal_recorded() -> TestResult {
    let (m, id) = beside_a_hidden_one().await?;
    let denied = async || -> Result<i64, Box<dyn std::error::Error>> {
        let mut tx = m.w.db.store.workspace(m.w.org, m.w.ws).await?;
        Ok(sqlx::query_scalar(
            "SELECT count(*) FROM audit_records a WHERE a.org_id = $1 AND a.workspace_id = $2 \
             AND a::text LIKE '%denied%' AND a::text LIKE '%' || $3 || '%'",
        )
        .bind(m.w.org)
        .bind(m.w.ws)
        .bind(id.to_string())
        .fetch_one(&mut *tx)
        .await?)
    };
    let mut before = denied().await?;
    for method in ["GET", "DELETE"] {
        let (status, free) = metric(&m.app, &m.w, m.bob, method, "free", None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {free}");
        assert_eq!(denied().await?, before, "{method}");
        let (status, unseen) = metric(&m.app, &m.w, m.bob, method, "revenue", None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {unseen}");
        before += 1;
        assert_eq!(denied().await?, before, "{method}");
    }

    grant(&m, "metric_view", id, "READ", "").await?;
    let mut writer = m.w.db.store.workspace(m.w.org, m.w.ws).await?;
    sqlx::query(
        "SELECT id FROM objects WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(m.w.org)
    .bind(m.w.ws)
    .bind(id)
    .fetch_one(&mut *writer)
    .await?;
    let load = metric(&m.app, &m.w, m.bob, "GET", "revenue", None);
    let (status, read) = tokio::time::timeout(std::time::Duration::from_secs(20), load).await??;
    assert_eq!(status, StatusCode::OK, "{read}");
    writer.rollback().await?;
    Ok(())
}

/// A transaction that holds the row of the metric view `id`.
async fn held_row(
    m: &MetricWorld,
    id: Uuid,
) -> Result<krishiv_platform_store::TenantTx, Box<dyn std::error::Error>> {
    let mut tx = m.w.db.store.workspace(m.w.org, m.w.ws).await?;
    sqlx::query(
        "SELECT id FROM objects WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(m.w.org)
    .bind(m.w.ws)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    Ok(tx)
}

/// Drives `call` until `calls` requests wait for a lock in the database, at least one of them for one that `holder` has.
/// Fails when `call` answers first, or nothing waits within 20 s.
async fn until_waiting<T: std::fmt::Debug>(
    m: &MetricWorld,
    holder: &mut krishiv_platform_store::TenantTx,
    calls: i64,
    call: &mut (impl Future<Output = T> + Unpin),
) -> TestResult {
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut **holder)
        .await?;
    let mut admin = m.w.db.connect_admin().await?;
    let seen = async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT count(*) >= $2 AND coalesce(bool_or($1 = ANY (by)), false) \
                 FROM (SELECT pg_blocking_pids(pid) AS by FROM pg_stat_activity \
                 WHERE datname = current_database() AND backend_type = 'client backend') AS b \
                 WHERE cardinality(by) > 0",
            )
            .bind(holder)
            .bind(calls)
            .fetch_one(&mut admin)
            .await?;
            if waiting {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        answer = call => Err(format!("answered without waiting: {answer:?}").into()),
        seen = tokio::time::timeout(std::time::Duration::from_secs(20), seen) => seen?,
    }
}

/// Runs one statement on the metric view `id`, with the organization as `$1`, the workspace as `$2` and `id` as `$3`.
async fn on_object(
    tx: &mut krishiv_platform_store::TenantTx,
    m: &MetricWorld,
    id: Uuid,
    sql: &'static str,
) -> TestResult {
    sqlx::query(sql)
        .bind(m.w.org)
        .bind(m.w.ws)
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

const DROPPED: &str = "UPDATE objects SET deleted_at = now(), deleted_by = owner_id, purge_after = now(), \
                       version = version + 1 WHERE org_id = $1 AND workspace_id = $2 AND id = $3";

/// A request that changes nothing of a metric view does not wait for its writer.
#[tokio::test]
async fn a_metric_view_is_locked_only_for_a_caller_who_may_change_it() -> TestResult {
    let (m, id) = beside_a_hidden_one().await?;
    let soon = std::time::Duration::from_secs(20);
    let writer = held_row(&m, id).await?;
    let plain = definition(Uuid::new_v4());
    let mut quiet = plain.clone();
    quiet["if_not_exists"] = json!(true);
    let mut replace = plain.clone();
    replace["or_replace"] = json!(true);
    for (method, body, expected) in [
        ("DELETE", None, StatusCode::NOT_FOUND),
        ("PUT", Some(plain.clone()), StatusCode::CONFLICT),
        ("PUT", Some(quiet.clone()), StatusCode::OK),
        ("PUT", Some(replace.clone()), StatusCode::CONFLICT),
    ] {
        let call = metric(&m.app, &m.w, m.bob, method, "revenue", body);
        let (status, answer) = tokio::time::timeout(soon, call).await??;
        assert_eq!(status, expected, "{method} {answer}");
    }
    // Seen, and not his to change.
    grant(&m, "metric_view", id, "READ", "").await?;
    for (method, body) in [("DELETE", None), ("PUT", Some(replace))] {
        let call = metric(&m.app, &m.w, m.bob, method, "revenue", body);
        let (status, answer) = tokio::time::timeout(soon, call).await??;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {answer}");
    }
    writer.rollback().await?;
    Ok(())
}

/// Replaces of one metric view take turns, and a change that waited works on what the one before it left.
#[tokio::test]
async fn changes_of_a_metric_view_take_turns() -> TestResult {
    let (m, id) = beside_a_hidden_one().await?;
    grant(&m, "metric_view", id, "MANAGE", "").await?;
    let replace = |version: Option<i64>| {
        let mut body = definition(Uuid::new_v4());
        body["or_replace"] = json!(true);
        if let Some(version) = version {
            body["if_version"] = json!(version);
        }
        metric(&m.app, &m.w, m.bob, "PUT", "revenue", Some(body))
    };

    // Both wait for the row before either has it.
    let mut writer = held_row(&m, id).await?;
    let mut both = Box::pin(async { tokio::join!(replace(None), replace(None)) });
    until_waiting(&m, &mut writer, 2, &mut both).await?;
    writer.rollback().await?;
    let (one, two) = both.await;
    let (one, two) = (one?, two?);
    assert_eq!(
        (one.0, two.0),
        (StatusCode::OK, StatusCode::OK),
        "{one:?} {two:?}"
    );
    let mut versions = [one.1["version"].as_i64(), two.1["version"].as_i64()];
    versions.sort_unstable();
    assert_eq!(versions, [Some(2), Some(3)]);
    let mut writer = held_row(&m, id).await?;
    let mut both = Box::pin(async { tokio::join!(replace(Some(3)), replace(Some(3))) });
    until_waiting(&m, &mut writer, 2, &mut both).await?;
    writer.rollback().await?;
    let (one, two) = both.await;
    let mut answers = [one?.0, two?.0];
    answers.sort_unstable();
    assert_eq!(answers, [StatusCode::OK, StatusCode::PRECONDITION_FAILED]);

    // Another writer changes it while a replace waits.
    let mut writer = held_row(&m, id).await?;
    let mut waiting = Box::pin(replace(None));
    until_waiting(&m, &mut writer, 1, &mut waiting).await?;
    on_object(
        &mut writer,
        &m,
        id,
        "UPDATE objects SET version = version + 1 WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .await?;
    writer.commit().await?;
    let (status, next) = waiting.await?;
    assert_eq!(
        (status, &next["version"]),
        (StatusCode::OK, &json!(6)),
        "{next}"
    );

    // Another writer drops it while a replace waits, which then creates.
    let mut writer = held_row(&m, id).await?;
    let mut waiting = Box::pin(replace(None));
    until_waiting(&m, &mut writer, 1, &mut waiting).await?;
    on_object(&mut writer, &m, id, DROPPED).await?;
    writer.commit().await?;
    let (status, made) = waiting.await?;
    assert_eq!(
        (status, &made["version"]),
        (StatusCode::OK, &json!(1)),
        "{made}"
    );
    assert_ne!(made["id"], json!(id));

    // And while a drop waits, which then finds nothing.
    let id = made["id"].as_str().ok_or("an id")?.parse()?;
    let mut writer = held_row(&m, id).await?;
    let mut waiting = Box::pin(metric(&m.app, &m.w, m.bob, "DELETE", "revenue", None));
    until_waiting(&m, &mut writer, 1, &mut waiting).await?;
    on_object(&mut writer, &m, id, DROPPED).await?;
    writer.commit().await?;
    let (status, gone) = waiting.await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{gone}");
    Ok(())
}

/// A replace that finds its metric view renamed after the wait keeps no lock on it while it creates a new one.
#[tokio::test]
async fn a_replace_lets_go_of_a_metric_view_that_changed_meanwhile() -> TestResult {
    let (m, id) = beside_a_hidden_one().await?;
    grant(&m, "metric_view", id, "MANAGE", "").await?;
    let mut body = definition(Uuid::new_v4());
    body["or_replace"] = json!(true);

    // As a drop of the schema does: the schema first, then what is in it.
    let mut dropper = m.w.db.store.workspace(m.w.org, m.w.ws).await?;
    sqlx::query(
        "SELECT id FROM schemas WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(m.w.org)
    .bind(m.w.ws)
    .bind(m.schema)
    .fetch_one(&mut *dropper)
    .await?;
    let mut writer = held_row(&m, id).await?;
    let mut waiting = Box::pin(metric(&m.app, &m.w, m.bob, "PUT", "revenue", Some(body)));
    until_waiting(&m, &mut writer, 1, &mut waiting).await?;
    on_object(
        &mut writer,
        &m,
        id,
        "UPDATE objects SET name = 'income', name_key = 'income', version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .await?;
    writer.commit().await?;
    // The name is free now, and the create waits for the schema.
    until_waiting(&m, &mut dropper, 1, &mut waiting).await?;
    on_object(
        &mut dropper,
        &m,
        id,
        "SELECT id FROM objects WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR UPDATE NOWAIT",
    )
    .await?;
    dropper.rollback().await?;
    let (status, made) = waiting.await?;
    assert_eq!(
        (status, &made["version"]),
        (StatusCode::OK, &json!(1)),
        "{made}"
    );
    assert_ne!(made["id"], json!(id));
    Ok(())
}

/// Loads a metric view that `gone` takes away meanwhile.
async fn load_while(gone: &'static str) -> TestResult {
    let (m, id) = beside_a_hidden_one().await?;
    grant(&m, "metric_view", id, "READ", "").await?;
    // The load finds the object and waits for its definition.
    let mut writer = m.w.db.store.workspace(m.w.org, m.w.ws).await?;
    sqlx::query("LOCK TABLE metric_views IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *writer)
        .await?;
    let mut load = Box::pin(metric(&m.app, &m.w, m.bob, "GET", "revenue", None));
    until_waiting(&m, &mut writer, 1, &mut load).await?;
    on_object(&mut writer, &m, id, gone).await?;
    writer.commit().await?;
    let (status, absent) = load.await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{absent}");
    Ok(())
}

/// A metric view that is dropped while it is loaded is absent.
#[tokio::test]
async fn a_metric_view_dropped_during_its_load_is_absent() -> TestResult {
    load_while(DROPPED).await
}

/// A metric view that is purged while it is loaded is absent.
#[tokio::test]
async fn a_metric_view_purged_during_its_load_is_absent() -> TestResult {
    load_while("DELETE FROM objects WHERE org_id = $1 AND workspace_id = $2 AND id = $3").await
}

/// `READ` on another person's metric view loads it and no more; `MANAGE` replaces and drops it.
#[tokio::test]
async fn a_metric_view_is_read_with_read_and_changed_with_manage() -> TestResult {
    let m = metric_world().await?;
    let MetricWorld { w, app, bob, .. } = &m;
    let bob = *bob;
    let create = definition(Uuid::new_v4());
    let (status, made) = metric(app, w, w.asha, "PUT", "revenue", Some(create)).await?;
    assert_eq!(status, StatusCode::OK, "{made}");
    let id: Uuid = made["id"].as_str().ok_or("an id")?.parse()?;
    // The statement is now bob's.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE console_statements SET owner_principal = $1 WHERE org_id = $2 AND workspace_id = $3")
        .bind(bob)
        .bind(w.org)
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    grant(&m, "catalog", m.catalog, "USE", "").await?;
    grant(&m, "schema", m.schema, "USE", "").await?;
    let mut replace = definition(Uuid::new_v4());
    replace["or_replace"] = json!(true);

    grant(&m, "metric_view", id, "READ", "").await?;
    let (status, read) = metric(app, w, bob, "GET", "revenue", None).await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    for (method, body) in [("PUT", Some(replace.clone())), ("DELETE", None)] {
        let (status, refused) = metric(app, w, bob, method, "revenue", body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {refused}");
    }

    grant(&m, "metric_view", id, "MANAGE", "").await?;
    let (status, replaced) = metric(app, w, bob, "PUT", "revenue", Some(replace)).await?;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    assert_eq!(replaced["version"], 2);
    let (status, gone) = metric(app, w, bob, "DELETE", "revenue", None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{gone}");
    Ok(())
}

/// A metric view is written only where the organization may write now, in a managed catalog.
#[tokio::test]
async fn a_metric_view_write_needs_a_managed_catalog_that_takes_writes() -> TestResult {
    let m = metric_world().await?;
    let MetricWorld { w, app, .. } = &m;
    let (status, made) = metric(
        app,
        w,
        w.asha,
        "PUT",
        "revenue",
        Some(definition(Uuid::new_v4())),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{made}");
    let mut replace = definition(Uuid::new_v4());
    replace["or_replace"] = json!(true);

    // The schema is the personal one of a person who is gone.
    change(
        &m,
        "UPDATE schemas SET personal_of = (SELECT principal_id FROM workspace_members \
         WHERE org_id = $2 AND workspace_id = $3 AND principal_id <> added_by) \
         WHERE org_id = $2 AND workspace_id = $3 AND id = $1",
    )
    .await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND id = $2")
        .bind(w.org)
        .bind(m.bob)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for (name, body) in [
        ("revenue", replace.clone()),
        ("new", definition(Uuid::new_v4())),
    ] {
        let (status, refused) = metric(app, w, w.asha, "PUT", name, Some(body)).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{name} {refused}");
    }
    change(
        &m,
        "UPDATE schemas SET personal_of = NULL WHERE org_id = $2 AND workspace_id = $3 AND id = $1",
    )
    .await?;

    // Not a managed catalog.
    change(
        &m,
        "UPDATE catalogs SET kind = 'shared_in', role = NULL WHERE org_id = $2 AND workspace_id = $3 \
         AND id = (SELECT catalog_id FROM schemas WHERE org_id = $2 AND workspace_id = $3 AND id = $1)",
    )
    .await?;
    let (status, refused) = metric(app, w, w.asha, "PUT", "revenue", Some(replace.clone())).await?;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{refused}");
    change(
        &m,
        "UPDATE catalogs SET kind = 'managed' WHERE org_id = $2 AND workspace_id = $3 \
         AND id = (SELECT catalog_id FROM schemas WHERE org_id = $2 AND workspace_id = $3 AND id = $1)",
    )
    .await?;

    // The organization is being deleted.
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE organizations SET state = 'deleting' WHERE id = $1")
        .bind(w.org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, refused) = metric(app, w, w.asha, "PUT", "revenue", Some(replace)).await?;
    assert!(!status.is_success(), "{refused}");
    Ok(())
}
