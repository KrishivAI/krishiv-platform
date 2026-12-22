// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement token exchange on the compute-internal listener (C-6, `statement_exchange.rs`; Postgres): an
//! open statement's assertion gives its statement token and nothing the request names changes which; every refusal
//! is the same `400 invalid_grant`; each exchange writes one `token.act_as` record (in the organization when the
//! row was found, an install record naming no person when the assertion was not verified); the member and source
//! limits refuse, count and record nothing; a database failure is `5xx`; internal tokens are no assertion and an
//! assertion is no bearer token on the catalog.

use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::connect_info::ConnectInfo;
use axum::http::{Request as HttpRequest, StatusCode, header};
use krishiv_platform_api::FrameConfig;
use krishiv_platform_api::internal::{InternalClaims, TokenKind};
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_identity::signer::Signer;
use krishiv_platform_identity::signer::statement::StatementAssertion;
use krishiv_platform_identity::throttle::{ExchangeLimits, Limit};
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_store::{Store, StoreConfig};
use krishiv_platform_telemetry::metrics::Metrics;
use platformd::compute_internal::{ICEBERG_ROOT, router_with_exchange};
use platformd::statement_exchange::{Exchange, STATEMENT_ROOT};
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use tower::ServiceExt as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const ISSUER: &str = "http://127.0.0.1:7400";
const GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const JWT: &str = "urn:ietf:params:oauth:token-type:jwt";

/// An owner-only directory of its own, removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!("krishiv-exchange-{}", Uuid::new_v4()));
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        Ok(Self(dir))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One organization, workspace, person `asha`, compute and member, and asha's statements on that member: `open`
/// (running), `old` (running, submitted a day ago) and `done` (failed).
struct World {
    db: krishiv_platform_testkit::TestDb,
    _dir: Dir,
    signer: Arc<Signer>,
    keys: PlatformKeys,
    org: Uuid,
    ws: Uuid,
    asha: Uuid,
    compute: Uuid,
    member: Uuid,
    open: Uuid,
    old: Uuid,
    done: Uuid,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = krishiv_platform_testkit::TestDb::new().await?;
    let (org, ws, asha, compute, member) = (
        Uuid::new_v4(),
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
    let mut ids = Vec::new();
    for (n, (state, age_hours)) in [("running", 0), ("running", 24), ("failed", 0)]
        .into_iter()
        .enumerate()
    {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, \
             member_id, session_id, operation_id, idempotency_key, request_hash, state, error_class, \
             submitted_at, finished_at, expires_at) \
             VALUES ($1, $2, $3, $4, 'console', $5, $6, gen_random_uuid(), gen_random_uuid(), \
             $7, sha256('r'::bytea), $8, CASE WHEN $8 = 'failed' THEN 'X' END, \
             now() - make_interval(hours => $9), \
             CASE WHEN $8 IN ('pending', 'running') THEN NULL ELSE now() END, now() + interval '1 hour')",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .bind(asha)
        .bind(compute)
        .bind(member)
        .bind(format!("k{n}"))
        .bind(state)
        .bind(age_hours)
        .execute(&mut *tx)
        .await?;
        ids.push(id);
    }
    tx.commit().await?;
    let dir = Dir::new()?;
    let (signer, _) = Signer::load_or_create(&dir.0, SystemTime::now())?;
    let keys = PlatformKeys::new();
    keys.replace([(signer.kid().to_owned(), signer.public_key())]);
    Ok(World {
        db,
        _dir: dir,
        signer: Arc::new(signer),
        keys,
        org,
        ws,
        asha,
        compute,
        member,
        open: ids[0],
        old: ids[1],
        done: ids[2],
    })
}

impl World {
    fn exchange(&self, store: Store, limits: ExchangeLimits, metrics: &Arc<Metrics>) -> Exchange {
        let signer = SignerSlot::default();
        signer.put(Arc::clone(&self.signer));
        Exchange {
            store,
            keys: self.keys.clone(),
            signer,
            issuer: Arc::from(ISSUER),
            limits: Arc::new(limits),
            metrics: Arc::clone(metrics),
        }
    }

    fn app(
        &self,
        limits: ExchangeLimits,
        metrics: &Arc<Metrics>,
    ) -> Result<Router, Box<dyn Error>> {
        Ok(router_with_exchange(
            &self.db.store,
            self.keys.clone(),
            FrameConfig::default(),
            self.exchange(self.db.store.clone(), limits, metrics),
        )?)
    }

    /// The assertion of `statement` for `principal` on `member`, submitted an hour ago.
    fn assertion(
        &self,
        statement: Uuid,
        principal: Uuid,
        member: Uuid,
    ) -> Result<String, Box<dyn Error>> {
        Ok(self.signer.statement_assertion(&StatementAssertion {
            issuer: ISSUER,
            member_id: member,
            principal_id: principal,
            groups: &[],
            actor: "program",
            statement_id: statement,
            submitted: SystemTime::now() - Duration::from_secs(3600),
        })?)
    }

    /// The `token.act_as` records: `(table, outcome, reason, principal, object, member, compute)`.
    async fn records(&self) -> Result<Vec<Record>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_as(
            "SELECT t, outcome, reason_class, principal_id, object_id, details->>'member', compute_id::text, \
                    client_ip::text \
             FROM (SELECT 'org' AS t, at, id, action, outcome, reason_class, principal_id, object_id, details, \
                          compute_id, client_ip FROM org_audit_records WHERE org_id = $1 \
                   UNION ALL SELECT 'install', at, id, action, outcome, reason_class, principal_id, object_id, \
                          details, compute_id, client_ip FROM install_audit_records) r \
             WHERE action = 'token.act_as' ORDER BY at, id",
        )
        .bind(self.org)
        .fetch_all(&mut admin)
        .await?)
    }
}

type Record = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn form(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn exchange_form(assertion: &str) -> String {
    form(&[
        ("grant_type", GRANT),
        ("subject_token", assertion),
        ("subject_token_type", JWT),
    ])
}

const PEER: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7));

/// `POST /token` from `peer`: the status, the body and the `Cache-Control`.
async fn post(
    app: &Router,
    peer: IpAddr,
    body: String,
) -> Result<(StatusCode, Value, String), Box<dyn Error>> {
    let mut request = HttpRequest::builder()
        .method("POST")
        .uri(format!("{STATEMENT_ROOT}/token"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))?;
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(peer, 40_000)));
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let cache = response
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = to_bytes(response.into_body(), 1 << 16).await?;
    Ok((status, serde_json::from_slice(&body)?, cache))
}

fn invalid_grant() -> Value {
    json!({ "error": "invalid_grant" })
}

fn limits(peer_tries: u32, member_tries: u32) -> ExchangeLimits {
    let window = Duration::from_secs(600);
    ExchangeLimits::new(
        Limit {
            tries: peer_tries,
            window,
        },
        Limit {
            tries: member_tries,
            window,
        },
    )
}

/// An open statement's assertion gives a 15-minute statement token of that statement, owner and member; the
/// `audience` and `scope` of the request (naming another statement) change nothing. One allowed record in the
/// organization names the person, the statement, the member and the compute.
#[tokio::test]
async fn an_open_statement_is_exchanged_and_the_request_names_nothing() -> TestResult {
    let w = world().await?;
    let metrics = Arc::new(Metrics::new());
    let app = w.app(ExchangeLimits::default(), &metrics)?;
    let assertion = w.assertion(w.open, w.asha, w.member)?;
    let other = format!("statement:{}", w.done);
    let body = form(&[
        ("grant_type", GRANT),
        ("subject_token", &assertion),
        ("subject_token_type", JWT),
        ("audience", &w.done.to_string()),
        ("scope", &other),
        ("resource", "elsewhere"),
    ]);
    let (status, answer, cache) = post(&app, PEER, body).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(cache, "no-store");
    assert_eq!(answer["token_type"], "Bearer");
    assert_eq!(answer["expires_in"], 900);
    assert_eq!(
        answer["issued_token_type"],
        "urn:ietf:params:oauth:token-type:access_token"
    );
    let token = answer["access_token"].as_str().ok_or("a token")?;
    let claims = w.keys.verify_at(token, SystemTime::now())?;
    let caller = serde_json::from_value::<InternalClaims>(claims)?.caller()?;
    assert_eq!(caller.kind, TokenKind::Statement);
    assert_eq!(
        (caller.holder_id, caller.workspace_id, caller.org_id),
        (w.member, w.ws, w.org)
    );
    let statement = caller.statement.ok_or("a statement claim")?;
    assert_eq!(
        (statement.statement_id, statement.principal_id),
        (w.open, w.asha)
    );

    let records = w.records().await?;
    assert_eq!(records.len(), 1, "{records:?}");
    let (table, outcome, reason, principal, object, member, compute, ip) = &records[0];
    assert_eq!((table.as_str(), outcome.as_str()), ("org", "allowed"));
    assert_eq!(reason, &None);
    assert_eq!(principal.as_deref(), Some(w.asha.to_string().as_str()));
    assert_eq!(object.as_deref(), Some(w.open.to_string().as_str()));
    assert_eq!(member.as_deref(), Some(w.member.to_string().as_str()));
    assert_eq!(compute.as_deref(), Some(w.compute.to_string().as_str()));
    assert!(
        ip.as_deref().is_some_and(|ip| ip.starts_with("10.0.0.7")),
        "{ip:?}"
    );
    Ok(())
}

/// The record names the kind of the principal the statement belongs to, exchanged or refused; a principal the
/// organization does not have is recorded as a person.
#[tokio::test]
async fn the_record_names_the_kind_of_the_principal() -> TestResult {
    let w = world().await?;
    let app = w.app(ExchangeLimits::default(), &Arc::new(Metrics::new()))?;
    let mut admin = w.db.connect_admin().await?;
    for kind in ["service", "agent"] {
        sqlx::query(
            "UPDATE principals SET kind = $2, email = NULL, email_key = NULL WHERE id = $1",
        )
        .bind(w.asha)
        .bind(kind)
        .execute(&mut admin)
        .await?;
        for (statement, want) in [(w.open, StatusCode::OK), (w.done, StatusCode::BAD_REQUEST)] {
            let assertion = w.assertion(statement, w.asha, w.member)?;
            let (status, answer, _) = post(&app, PEER, exchange_form(&assertion)).await?;
            assert_eq!(status, want, "{kind}: {answer}");
        }
    }
    let unknown = w.assertion(w.open, Uuid::new_v4(), w.member)?;
    let (status, ..) = post(&app, PEER, exchange_form(&unknown)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let allowed: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT principal_kind FROM org_audit_records WHERE org_id = $1 AND action = 'token.act_as' ORDER BY at, id",
    )
    .bind(w.org)
    .fetch_all(&mut admin)
    .await?;
    let refused: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT principal_kind FROM install_audit_records WHERE action = 'token.act_as' ORDER BY at, id",
    )
    .fetch_all(&mut admin)
    .await?;
    let kinds = |found: &[Option<String>]| found.iter().flatten().cloned().collect::<Vec<_>>();
    assert_eq!(kinds(&allowed), ["service", "agent"]);
    assert_eq!(kinds(&refused), ["service", "agent", "person"]);
    Ok(())
}

/// Every refusal is the same `400 {"error":"invalid_grant"}` with `no-store`, and writes one record: an install
/// record naming no person when the assertion was not verified, one naming the owner and the statement when its
/// row is not open (finished, older than 23 hours, another member's or another owner's).
#[tokio::test]
async fn every_refusal_is_the_same_and_recorded() -> TestResult {
    let w = world().await?;
    let metrics = Arc::new(Metrics::new());
    let app = w.app(ExchangeLimits::default(), &metrics)?;
    let open = w.assertion(w.open, w.asha, w.member)?;
    let now = SystemTime::now();
    let member_token = w
        .signer
        .compute_internal_token(w.org, w.ws, w.member, now)?;
    let statement_token = w
        .signer
        .statement_token(w.org, w.ws, w.member, w.open, w.asha, now)?;
    let unverified = [
        String::new(),
        "%zz".to_owned(),
        form(&[
            ("grant_type", "password"),
            ("subject_token", &open),
            ("subject_token_type", JWT),
        ]),
        form(&[
            ("grant_type", GRANT),
            ("subject_token", &open),
            ("subject_token_type", "x"),
        ]),
        form(&[("grant_type", GRANT), ("subject_token_type", JWT)]),
        format!("{}&grant_type={}", exchange_form(&open), encode(GRANT)),
        exchange_form("not.a.token"),
        exchange_form(&member_token),
        exchange_form(&statement_token),
    ];
    for body in &unverified {
        let (status, answer, cache) = post(&app, PEER, body.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
        assert_eq!(answer, invalid_grant(), "{body}");
        assert_eq!(cache, "no-store", "{body}");
    }
    let not_open = [
        w.assertion(w.done, w.asha, w.member)?,
        w.assertion(w.old, w.asha, w.member)?,
        w.assertion(w.open, w.asha, Uuid::new_v4())?,
        w.assertion(w.open, Uuid::new_v4(), w.member)?,
    ];
    for assertion in &not_open {
        let (status, answer, _) = post(&app, PEER, exchange_form(assertion)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(answer, invalid_grant());
    }

    let records = w.records().await?;
    assert_eq!(
        records.len(),
        unverified.len() + not_open.len(),
        "{records:?}"
    );
    for (table, outcome, reason, principal, object, ..) in &records[..unverified.len()] {
        assert_eq!(
            (table.as_str(), outcome.as_str(), reason.as_deref()),
            ("install", "denied", Some("assertion_refused"))
        );
        assert_eq!((principal, object), (&None, &None), "no person is named");
    }
    for (table, outcome, reason, principal, object, ..) in &records[unverified.len()..] {
        assert_eq!(
            (table.as_str(), outcome.as_str(), reason.as_deref()),
            ("install", "denied", Some("statement_not_open"))
        );
        assert!(principal.is_some() && object.is_some());
    }
    assert!(
        !metrics
            .render()
            .contains("statement_exchanges_limited_total{")
    );
    Ok(())
}

/// Over the member's limit, a verified assertion is refused as every other, counted, and not recorded.
#[tokio::test]
async fn the_member_limit_holds_and_records_nothing() -> TestResult {
    let w = world().await?;
    let metrics = Arc::new(Metrics::new());
    let app = w.app(limits(50, 2), &metrics)?;
    let assertion = w.assertion(w.open, w.asha, w.member)?;
    for n in 0..2 {
        let (status, answer, _) = post(&app, PEER, exchange_form(&assertion)).await?;
        assert_eq!(status, StatusCode::OK, "{n}: {answer}");
    }
    // Another peer address: the member's window is the member's.
    let elsewhere = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8));
    let (status, answer, _) = post(&app, elsewhere, exchange_form(&assertion)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer, invalid_grant());
    assert_eq!(w.records().await?.len(), 2);
    assert!(
        metrics
            .render()
            .contains("krishiv_platform_statement_exchanges_limited_total{reason=\"member\"} 1")
    );
    Ok(())
}

/// Over the source address's limit, a request is refused before its assertion is read: counted, not recorded.
/// A verified assertion gives its try back, so a peer is limited only by what it cannot prove.
#[tokio::test]
async fn the_source_limit_refuses_before_any_read_and_records_nothing() -> TestResult {
    let w = world().await?;
    let metrics = Arc::new(Metrics::new());
    let app = w.app(limits(2, 50), &metrics)?;
    let good = w.assertion(w.open, w.asha, w.member)?;
    for _ in 0..3 {
        let (status, answer, _) = post(&app, PEER, exchange_form(&good)).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    for _ in 0..2 {
        let (status, _, _) = post(&app, PEER, exchange_form("bad")).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    for body in [exchange_form("bad"), exchange_form(&good)] {
        let (status, answer, _) = post(&app, PEER, body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(answer, invalid_grant());
    }
    assert_eq!(w.records().await?.len(), 5);
    assert!(
        metrics.render().contains(
            "krishiv_platform_statement_exchanges_limited_total{reason=\"peer_address\"} 2"
        )
    );
    Ok(())
}

/// A database that cannot be reached is a failure of platformd: `500 server_error`, verified or not.
#[tokio::test]
async fn a_database_failure_is_a_server_error() -> TestResult {
    let w = world().await?;
    let metrics = Arc::new(Metrics::new());
    let nowhere = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(1)
        .username("nobody");
    let down = Store::connect_lazy(&StoreConfig {
        app: nowhere.clone(),
        cross_org: nowhere.clone(),
        position: nowhere.clone(),
        housekeeping: nowhere,
        app_max_connections: 1,
        cross_org_max_connections: 1,
        acquire_timeout: Duration::from_millis(500),
    });
    let app = router_with_exchange(
        &down,
        w.keys.clone(),
        FrameConfig::default(),
        w.exchange(down.clone(), ExchangeLimits::default(), &metrics),
    )?;
    for assertion in [w.assertion(w.open, w.asha, w.member)?, "bad".to_owned()] {
        let (status, answer, cache) = post(&app, PEER, exchange_form(&assertion)).await?;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{answer}");
        assert_eq!(answer, json!({ "error": "server_error" }));
        assert_eq!(cache, "no-store");
    }
    Ok(())
}

/// An assertion is no bearer token on the catalog: `401`; the key set is served without a token.
#[tokio::test]
async fn an_assertion_is_refused_on_the_catalog_and_the_keys_are_served() -> TestResult {
    let w = world().await?;
    let metrics = Arc::new(Metrics::new());
    let app = w.app(ExchangeLimits::default(), &metrics)?;
    let assertion = w.assertion(w.open, w.asha, w.member)?;
    let request = HttpRequest::builder()
        .uri(format!("{ICEBERG_ROOT}/v1/config?warehouse=w/main"))
        .header(header::AUTHORIZATION, format!("Bearer {assertion}"))
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let request = HttpRequest::builder()
        .uri(format!("{STATEMENT_ROOT}/keys"))
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 1 << 16).await?)?;
    let kids: Vec<&str> = body["keys"]
        .as_array()
        .ok_or("a key list")?
        .iter()
        .filter_map(|k| k["kid"].as_str())
        .collect();
    assert_eq!(kids, [w.signer.kid()]);
    Ok(())
}
