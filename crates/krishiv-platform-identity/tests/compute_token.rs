// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute and statement token routes (`compute_token.rs`) through the frame against a migrated database, with the
//! `RUN` answer given by the test: who may ask, what is minted and recorded, and what an install with no signer says.
//! Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::time::SystemTime;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::compute_token::{self, ComputeRun, SignerSlot};
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::signer::Signer;
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ComputeId, PersonId, PlatformId as _, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const COMPUTE: Uuid = Uuid::from_u128(0xC0);

/// Every caller holds `USE` on every workspace: the routes' own decision is the test's subject.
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

/// `RUN` on the compute `etl` ([`COMPUTE`]), a refusal on `locked`, and no other compute.
#[derive(Debug)]
struct Run;

impl ComputeRun for Run {
    fn run<'a>(
        &'a self,
        _caller: &'a Caller,
        _support: Option<&'a str>,
        _workspace_id: Uuid,
        compute: &'a str,
    ) -> BoxFuture<'a, Result<Uuid, ApiError>> {
        Box::pin(async move {
            match compute {
                "etl" => Ok(COMPUTE),
                "locked" => Err(ApiError::permission_denied("No.", json!([]))),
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
            .with_compute_tokens(Arc::new(Run), slot.clone());
        let table = RouteTable::new(compute_token::entries())
            .map_err(|p| format!("the table is valid: {p:?}"))?;
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .access(Arc::new(Anyone))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let app = compute_token::mount(router)?.finish(api, FrameConfig::default())?;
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
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: self.person,
                name: "driver",
                scope,
                expiry: Expiry::Longest,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        tx.commit().await?;
        Ok(made.text.expose().to_owned())
    }

    /// `POST …/computes/{rest}` in the workspace.
    async fn post(
        &self,
        rest: &str,
        bearer: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let mut request = Request::post(format!("/api/v1/w/{ws}/computes/{rest}"))
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"));
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    /// `(action, principal, object)` of the workspace's records of the two mints, oldest first.
    async fn records(&self) -> Result<Vec<(String, String, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT action, principal_id, object_kind || '/' || object_id FROM audit_records \
             WHERE action LIKE 'token.%' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }
}

/// The claims of an answer's token.
fn claims(answer: &Value) -> Result<Value, Box<dyn Error>> {
    let token = answer["token"].as_str().ok_or("no token")?;
    let payload = token.split('.').nth(1).ok_or("not a JWS")?;
    Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?)
}

#[tokio::test]
async fn a_caller_who_may_run_gets_each_token_and_each_is_recorded() -> TestResult {
    let world = World::new().await?;
    world.sign()?;
    let bearer = world.bearer(TokenScope::Write).await?;
    let (status, compute) = world.post("etl/tokens", &bearer, None).await?;
    assert_eq!(status, StatusCode::CREATED, "{compute}");
    let (status, statement) = world
        .post("etl/statement-tokens", &bearer, Some(json!({})))
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{statement}");
    for (answer, compute_id, life) in [
        (&compute, Value::Null, 15 * 60),
        (&statement, json!(COMPUTE), 5 * 60),
    ] {
        let claims = claims(answer)?;
        let from = claims["iat"].as_i64().ok_or("no iat")?;
        assert_eq!(claims["exp"].as_i64(), Some(from + life));
        assert_eq!(claims["sub"], world.person.to_string());
        assert_eq!(claims["org_id"], world.org.to_string());
        assert_eq!(claims["workspace_id"], world.ws.to_string());
        assert_eq!(claims["compute_id"], compute_id);
        let ends: jiff::Timestamp = answer["expires_at"].as_str().ok_or("no end")?.parse()?;
        assert_eq!(claims["exp"], ends.as_second());
    }
    let who = PersonId::from_uuid(world.person).to_string();
    let object = format!("compute/{}", ComputeId::from_uuid(COMPUTE));
    assert_eq!(
        world.records().await?,
        ["token.compute", "token.statement"].map(|a| (a.to_owned(), who.clone(), object.clone()))
    );
    Ok(())
}

/// The signed token names no scope, so a token that may not do everything its holder may gets none.
#[tokio::test]
async fn a_read_and_a_run_token_get_no_signed_token() -> TestResult {
    let world = World::new().await?;
    world.sign()?;
    for scope in [TokenScope::Read, TokenScope::Run] {
        let bearer = world.bearer(scope).await?;
        for (route, body) in [("tokens", None), ("statement-tokens", Some(json!({})))] {
            let (status, answer) = world.post(&format!("etl/{route}"), &bearer, body).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{scope:?} {route}: {answer}");
            assert!(answer.get("token").is_none(), "{answer}");
        }
    }
    assert_eq!(world.records().await?, []);
    Ok(())
}

/// A compute the caller does not see is `404` and one it may not run on `403`, with or without a signer; the
/// handle-bound form has no space to name yet.
#[tokio::test]
async fn the_decision_comes_before_the_signer() -> TestResult {
    let world = World::new().await?;
    let bearer = world.bearer(TokenScope::Write).await?;
    let (status, answer) = world.post("etl/tokens", &bearer, None).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    for signed in [false, true] {
        if signed {
            world.sign()?;
        }
        for (compute, want) in [
            ("absent", StatusCode::NOT_FOUND),
            ("locked", StatusCode::FORBIDDEN),
        ] {
            for (route, body) in [("tokens", None), ("statement-tokens", Some(json!({})))] {
                let (status, answer) = world
                    .post(&format!("{compute}/{route}"), &bearer, body)
                    .await?;
                assert_eq!(status, want, "{compute} {route}: {answer}");
            }
        }
        let bound = json!({"statement": "stmt_1", "space": "spc_1"});
        let (status, answer) = world
            .post("etl/statement-tokens", &bearer, Some(bound))
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    }
    assert_eq!(world.records().await?, []);
    Ok(())
}
