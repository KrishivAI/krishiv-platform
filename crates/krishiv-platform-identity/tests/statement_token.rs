// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement token route (`statement_token.rs`) through the frame against a migrated database, with the
//! compute's answer given by the test: who may ask, what is minted and recorded, the body, the limits, and the
//! order of the refusals. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::workspace_token::compute_audience;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::signer::Signer;
use krishiv_platform_identity::statement_token::{self, StatementCompute};
use krishiv_platform_identity::throttle::{Limit, StatementLimits};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, PersonId, PlatformId as _, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The compute that serves statements, at [`ENDPOINT`].
const SERVING: Uuid = Uuid::from_u128(0xC0);
/// A compute the caller sees and may not run on.
const LOCKED: Uuid = Uuid::from_u128(0xC1);
/// A compute the caller may run on that serves no statements.
const JOBS: Uuid = Uuid::from_u128(0xC2);
const ENDPOINT: &str = "https://etl.computes.example.com";

/// Every caller holds `USE` on every workspace: the route's own decision is the test's subject.
#[derive(Debug)]
struct Anyone;

impl AccessCheck for Anyone {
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

/// [`SERVING`] serves statements, [`LOCKED`] is refused, [`JOBS`] serves none, and no other compute is there.
#[derive(Debug)]
struct Surface;

impl StatementCompute for Surface {
    fn surface<'a>(
        &'a self,
        _caller: &'a Caller,
        _recorder: &'a Recorder,
        _workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<String, ApiError>> {
        Box::pin(async move {
            match compute_id {
                SERVING => Ok(ENDPOINT.to_owned()),
                LOCKED => Err(ApiError::permission_denied("No.", json!([]))),
                JOBS => Err(ApiError::new(ErrorCode::Conflict, "No statements here.")),
                _ => Err(ApiError::not_found()),
            }
        })
    }
}

struct World {
    db: TestDb,
    app: Router,
    slot: SignerSlot,
    org: Uuid,
    ws: Uuid,
    person: Uuid,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let slot = SignerSlot::default();
        let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.2.0")
            .with_statement_tokens(Arc::new(Surface), slot.clone())
            .with_statement_limits(StatementLimits::new(
                Limit {
                    tries: 3,
                    // Real time: longer than any run of the test.
                    window: Duration::from_secs(3600),
                },
                Limit {
                    tries: 100,
                    window: Duration::from_secs(60),
                },
            ));
        let table = RouteTable::new(statement_token::entries())
            .map_err(|p| format!("the table is valid: {p:?}"))?;
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .access(Arc::new(Anyone))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let app = statement_token::mount(router)?.finish(api, FrameConfig::default())?;
        let mut tx = db.store.cross_organization().await?;
        let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
        tx.commit().await?;
        let made = redeem(
            &db.store,
            &SetupRequest {
                code: &link.secret,
                organization: Some("Acme"),
                name: "Asha Rao",
                email: "asha@example.com",
                password: "a long enough password",
            },
        )
        .await?;
        let (org, person) = (made.org_id, made.principal_id);
        let ws = made.workspace_id.ok_or("setup makes a workspace")?;
        made.tx.commit().await?;
        Ok(Self {
            db,
            app,
            slot,
            org,
            ws,
            person,
        })
    }

    /// Puts a fresh signer in the slot.
    fn sign(&self) -> TestResult {
        let dir = std::env::temp_dir().join(format!("krishiv-tokens-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let made = Signer::load_or_create(&dir, SystemTime::now());
        std::fs::remove_dir_all(&dir)?;
        self.slot.put(Arc::new(made?.0));
        Ok(())
    }

    async fn bearer(&self, scope: TokenScope) -> Result<String, Box<dyn Error>> {
        self.bearer_until(scope, Expiry::Longest).await
    }

    async fn bearer_until(
        &self,
        scope: TokenScope,
        expiry: Expiry<'_>,
    ) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: self.person,
                name: "driver",
                scope,
                expiry,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        tx.commit().await?;
        Ok(made.text.expose().to_owned())
    }

    /// `POST …/computes/{rest}` in the workspace with `body`.
    async fn post(
        &self,
        rest: &str,
        bearer: &str,
        body: &'static str,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let request = Request::post(format!("/api/v1/w/{ws}/computes/{rest}"))
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"));
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body))?)
            .await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    /// `(action, principal, object)` of the workspace's records of the mint, oldest first.
    async fn records(&self) -> Result<Vec<(String, String, String, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT action, principal_id, object_kind || '/' || object_id, outcome FROM audit_records \
             WHERE action LIKE 'token.%' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// The `token.statement` record the caller leaves on `compute` with `outcome`, as [`World::records`] reads it.
    fn record(&self, compute: Uuid, outcome: &str) -> (String, String, String, String) {
        (
            "token.statement".to_owned(),
            PersonId::from_uuid(self.person).to_string(),
            format!("compute/{}", ComputeId::from_uuid(compute)),
            outcome.to_owned(),
        )
    }
}

/// [R 6]: a statement token never outlives the token that asked for it.
#[tokio::test]
async fn a_statement_token_ends_no_later_than_its_bearer() -> TestResult {
    let world = World::new().await?;
    world.sign()?;
    let end = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::from_secs(5 * 60))?
        .round(jiff::Unit::Second)?;
    let bearer = world
        .bearer_until(TokenScope::Write, Expiry::At(&end.to_string()))
        .await?;
    let compute = ComputeId::from_uuid(SERVING);
    let (status, answer) = world
        .post(&format!("{compute}/statement-tokens"), &bearer, "")
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let claims = claims(&answer)?;
    assert_eq!(claims["exp"].as_i64(), Some(end.as_second()), "{claims}");
    Ok(())
}

/// The claims of an answer's token.
fn claims(answer: &Value) -> Result<Value, Box<dyn Error>> {
    let token = answer["token"].as_str().ok_or("no token")?;
    let payload = token.split('.').nth(1).ok_or("not a JWS")?;
    Ok(serde_json::from_slice(
        &URL_SAFE_NO_PAD.decode(payload).map_err(|e| e.to_string())?,
    )?)
}

fn path(compute: Uuid) -> String {
    format!("{}/statement-tokens", ComputeId::from_uuid(compute))
}

#[tokio::test]
async fn a_caller_who_may_run_gets_the_computes_own_token_and_it_is_recorded() -> TestResult {
    let world = World::new().await?;
    world.sign()?;
    let bearer = world.bearer(TokenScope::Write).await?;
    for body in ["", "{}"] {
        let (status, answer) = world.post(&path(SERVING), &bearer, body).await?;
        assert_eq!(status, StatusCode::CREATED, "{body:?}: {answer}");
        let claims = claims(&answer)?;
        let from = claims["iat"].as_i64().ok_or("no iat")?;
        assert_eq!(claims["exp"].as_i64(), Some(from + 10 * 60));
        let ws = WorkspaceId::from_uuid(world.ws);
        let compute = ComputeId::from_uuid(SERVING);
        assert_eq!(claims["aud"], compute_audience(ws, compute));
        assert_eq!(claims["sub"], world.person.to_string());
        assert_eq!(claims["workspace_id"], world.ws.to_string());
        assert_eq!(claims["compute_id"], SERVING.to_string());
        let ends: jiff::Timestamp = answer["expires_at"].as_str().ok_or("no end")?.parse()?;
        assert_eq!(claims["exp"], ends.as_second());
        assert_eq!(answer["compute"], compute.to_string());
        assert_eq!(answer["endpoint"], ENDPOINT);
    }
    let one = world.record(SERVING, "allowed");
    assert_eq!(world.records().await?, [one.clone(), one]);
    Ok(())
}

/// The signed token names no scope, so a token that may not do everything its holder may gets none.
#[tokio::test]
async fn a_read_and_a_run_token_get_no_statement_token() -> TestResult {
    let world = World::new().await?;
    world.sign()?;
    for scope in [TokenScope::Read, TokenScope::Run] {
        let bearer = world.bearer(scope).await?;
        let (status, answer) = world.post(&path(SERVING), &bearer, "").await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{scope:?}: {answer}");
        assert!(answer.get("token").is_none(), "{answer}");
    }
    assert_eq!(world.records().await?, []);
    Ok(())
}

/// A name in place of the id, a hidden compute, one the caller may not run on and one with no statements are each
/// refused before the signer is asked; with no signer an allowed compute is `503`. Each refusal after the decision
/// leaves a `failed` record.
#[tokio::test]
async fn the_refusals_come_before_the_signer() -> TestResult {
    let world = World::new().await?;
    let bearer = world.bearer(TokenScope::Write).await?;
    let (status, answer) = world.post(&path(SERVING), &bearer, "").await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    for signed in [false, true] {
        if signed {
            world.sign()?;
        }
        for (rest, want) in [
            ("etl/statement-tokens".to_owned(), StatusCode::NOT_FOUND),
            (path(Uuid::from_u128(0xC9)), StatusCode::NOT_FOUND),
            (path(LOCKED), StatusCode::FORBIDDEN),
            (path(JOBS), StatusCode::CONFLICT),
        ] {
            let (status, answer) = world.post(&rest, &bearer, "").await?;
            assert_eq!(status, want, "{rest}: {answer}");
        }
    }
    // The `503` and each `409` leave a `failed` record; a name, a hidden compute and the `403` of the rules leave none
    // here (the access check writes its own).
    let failed = |compute| world.record(compute, "failed");
    assert_eq!(
        world.records().await?,
        [failed(SERVING), failed(JOBS), failed(JOBS)]
    );
    Ok(())
}

/// The handle-bound form is not served yet, and a body that is neither form is refused, before anything is minted.
#[tokio::test]
async fn a_body_other_than_empty_is_refused() -> TestResult {
    let world = World::new().await?;
    world.sign()?;
    let bearer = world.bearer(TokenScope::Write).await?;
    for body in [
        r#"{"statement": "stm_x", "space": "spc_y"}"#,
        r#"{"other": 1}"#,
        "[]",
    ] {
        let (status, answer) = world.post(&path(SERVING), &bearer, body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
    }
    assert_eq!(world.records().await?, []);
    Ok(())
}

/// The fourth mint for one compute within the window is `429` with `Retry-After`; another compute still answers.
#[tokio::test]
async fn the_mints_for_one_compute_are_limited() -> TestResult {
    let world = World::new().await?;
    world.sign()?;
    let bearer = world.bearer(TokenScope::Write).await?;
    for _ in 0..3 {
        let (status, answer) = world.post(&path(SERVING), &bearer, "").await?;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
    }
    let (status, answer) = world.post(&path(SERVING), &bearer, "").await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{answer}");
    let (status, answer) = world.post(&path(JOBS), &bearer, "").await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    let allowed = world.record(SERVING, "allowed");
    assert_eq!(
        world.records().await?,
        [
            allowed.clone(),
            allowed.clone(),
            allowed,
            world.record(JOBS, "failed")
        ]
    );
    Ok(())
}
