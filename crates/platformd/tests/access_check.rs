// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /internal/compute/v1/access:check` on the compute-internal listener (ACC-1; Postgres): who may open a
//! session on a compute, each refusal's reason, and the record of a refused `RUN`; and the grant of a session: its
//! open, renewal, close and sweep, and its exchange for a token of the AI gateway.

use std::error::Error;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request as HttpRequest, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_api::FrameConfig;
use krishiv_platform_api::internal::{COMPUTE_INTERNAL_AUDIENCE, Program, VerifyToken};
use krishiv_platform_identity::authority::{Authority, ROLE_STATEMENTS};
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_identity::signer::Signer;
use krishiv_platform_identity::throttle::ActAsLimits;
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_store::install::init_identity;
use krishiv_platform_store::queue::housekeeping::{ExpiredSessionGrants, Step, Work as _};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ComputeId, OrgId, PersonId, PlatformId as _, WorkspaceId};
use platformd::compute_internal::{router, router_with_exchange};
use platformd::install_authority::InstallAuthority;
use platformd::statement_exchange::Exchange;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const PATH: &str = "/internal/compute/v1/access:check";
const MCP: &str = "krishiv-dataplane/platform-mcp";
/// The id of the client [`CLIENT_UUID`].
const CLIENT: &str = "mcpc_00000000000000000000000001";
const CLIENT_UUID: Uuid = Uuid::from_u128(1);
/// A certificate's fingerprint.
const SHA256: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

/// Workspace `w` with asha, who owns the compute, mira, a member without a grant, and one running member of the
/// compute, whose token calls.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    asha: Uuid,
    mira: Uuid,
    compute: Uuid,
    member: Uuid,
    metrics: Arc<Metrics>,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let w = World {
        db: TestDb::new().await?,
        metrics: Arc::default(),
        org: Uuid::new_v4(),
        ws: Uuid::new_v4(),
        asha: Uuid::new_v4(),
        mira: Uuid::new_v4(),
        compute: Uuid::new_v4(),
        member: Uuid::new_v4(),
    };
    let label = format!("l{}", w.ws.simple());
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(w.org)
        .execute(&mut *tx)
        .await?;
    for (id, name) in [(w.asha, "asha"), (w.mira, "mira")] {
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, 'person', $3, $3, $3 || '@x', $3 || '@x', 'active')",
        )
        .bind(w.org)
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    w.exec(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
         VALUES ($1, $2, $3, $3), ($1, $2, $4, $3)",
        &[w.asha, w.mira],
    )
    .await?;
    w.exec(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by, idle_timeout) \
         VALUES ($1, $2, $3, 'C1', 'c1', 'caaaaaaaaaaaaaaaaaaaaaaaab', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4, 1800)",
        &[w.compute, w.asha],
    )
    .await?;
    w.exec(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
        &[w.compute],
    )
    .await?;
    w.exec(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
         accepts_new, address) VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, '127.0.0.1:15003')",
        &[w.member, w.compute],
    )
    .await?;
    Ok(w)
}

impl World {
    /// One statement in a transaction of the workspace: `$1` the organization, `$2` the workspace, then `binds`.
    async fn exec(&self, sql: &'static str, binds: &[Uuid]) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let mut query = sqlx::query(sql).bind(self.org).bind(self.ws);
        for bind in binds {
            query = query.bind(*bind);
        }
        query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records the MCP token `jti` of `principal` through [`CLIENT`], ending `ends` seconds from now.
    async fn mcp_token(&self, jti: &str, principal: Uuid, ends: i32) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, issued_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, now() - interval '1 hour', now() + make_interval(secs => $6))",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(jti)
        .bind(principal)
        .bind(CLIENT)
        .bind(f64::from(ends))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Registers the client `client` and signs `principal` in to it.
    async fn sign_in(&self, principal: Uuid, client: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO oauth_clients (org_id, id, name, redirect_uris) \
             VALUES ($1, $2, 'a client', ARRAY['http://127.0.0.1/cb']) ON CONFLICT DO NOTHING",
        )
        .bind(self.org)
        .bind(client)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO oauth_consents (org_id, id, client_id, workspace_id, principal_id, redirect_uri, \
             challenge, code_hash, redeemed_at, expires_at) \
             VALUES ($1, gen_random_uuid(), $3, $2, $4, 'http://127.0.0.1/cb', repeat('x', 43), \
             sha256(convert_to(gen_random_uuid()::text, 'UTF8')), now(), now() + interval '1 day')",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(client)
        .bind(principal)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The listener for a member token of the kind `kind`.
    fn app(
        &self,
        kind: &str,
        authority: Option<Arc<InstallAuthority>>,
    ) -> Result<Router, Box<dyn Error>> {
        let verifier = Fixed(json!({
            "aud": COMPUTE_INTERNAL_AUDIENCE,
            "kind": kind,
            "member_id": self.member,
            "workspace_id": self.ws,
            "org_id": self.org,
        }));
        Ok(router(
            &self.db.store,
            verifier,
            FrameConfig::default(),
            authority,
            Arc::clone(&self.metrics),
        )?)
    }

    /// The samples of the counter of refused checks.
    fn refusals(&self) -> Vec<String> {
        self.metrics
            .render()
            .lines()
            .filter_map(|line| line.strip_prefix("krishiv_platform_access_check_refused_total"))
            .map(str::to_owned)
            .collect()
    }

    fn compute_id(&self) -> String {
        format!(
            "{}/{}",
            WorkspaceId::from_uuid(self.ws),
            ComputeId::from_uuid(self.compute)
        )
    }

    /// The request of a session the compute proved with `method`.
    fn token(&self, principal: Uuid, method: &str) -> Value {
        json!({
            "kind": "token",
            "compute_id": self.compute_id(),
            "verb": "RUN",
            "session_id": "s1",
            "subject": { "name": principal.to_string(), "tenant": "any", "method": method },
        })
    }

    /// The request of a session the platform MCP opens for `principal`.
    fn program(&self, principal: Uuid, jti: &str) -> Value {
        json!({
            "kind": "program",
            "compute_id": self.compute_id(),
            "verb": "RUN",
            "session_id": "s1",
            "subject": { "name": principal.to_string() },
            "actor": CLIENT,
            "jti": jti,
            "program": { "name": MCP, "sha256": SHA256 },
        })
    }

    /// Asha grants `RUN` on the compute to `grantee`.
    async fn grant_run(&self, grantee: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
             granted_by) VALUES ($1, $2, gen_random_uuid(), 'compute', $3, 'RUN', '', $4, $5)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(self.compute.to_string())
        .bind(grantee)
        .bind(self.asha)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// What each `compute.run` record says of the session asked about, oldest first.
    async fn sessions(&self) -> Result<Vec<Asked>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_as(
            "SELECT reason_class, token_id, session_id, details->>'program_sha256' FROM audit_records \
             WHERE workspace_id = $1 AND action = 'compute.run' ORDER BY at, id",
        )
        .bind(self.ws)
        .fetch_all(&mut admin)
        .await?)
    }

    /// The `compute.run` records: principal, object, outcome, reason and token, oldest first.
    async fn records(&self) -> Result<Vec<Record>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_as(
            "SELECT principal_id, object_id, outcome, reason_class, token_id, chain IS NOT NULL FROM audit_records \
             WHERE workspace_id = $1 AND action = 'compute.run' ORDER BY at, id",
        )
        .bind(self.ws)
        .fetch_all(&mut admin)
        .await?)
    }
}

/// The principal, the object, the outcome, the reason, the token and whether the record holds a chain.
type Record = (String, String, String, Option<String>, Option<String>, bool);

/// The reason, the token, the session and the program's fingerprint.
type Asked = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn asked(reason: &str, token: Option<&str>, program: Option<&str>) -> Asked {
    (
        Some(reason.to_owned()),
        token.map(str::to_owned),
        Some("s1".to_owned()),
        program.map(str::to_owned),
    )
}

/// Gives its claims for the token `good`, refuses the rest.
#[derive(Clone)]
struct Fixed(Value);

impl VerifyToken for Fixed {
    fn verify(&self, token: &str) -> Result<Value, String> {
        (token == "good")
            .then(|| self.0.clone())
            .ok_or_else(|| "not the test's token".to_owned())
    }
}

async fn ask(app: &Router, body: &Value) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = HttpRequest::post(PATH)
        .header(header::AUTHORIZATION, "Bearer good")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 16).await?;
    Ok((status, serde_json::from_slice(&body)?))
}

fn refused(reason: &str) -> (StatusCode, Value) {
    (
        StatusCode::OK,
        json!({ "allowed": false, "reason": reason }),
    )
}

fn with(mut body: Value, field: &str, value: Value) -> Value {
    body[field] = value;
    body
}

/// Waits, when fewer than 15 s of the current minute are left, until the next minute starts.
async fn room_in_the_minute() {
    let second = jiff::Timestamp::now().as_second().rem_euclid(60);
    if second >= 45 {
        let left = u64::try_from(60 - second).unwrap_or(15);
        tokio::time::sleep(Duration::from_millis(left * 1000 + 100)).await;
    }
}

#[tokio::test]
async fn a_question_without_a_good_member_token_is_401() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    for authorization in [None, Some("Bearer bad"), Some("Basic good")] {
        let mut request = HttpRequest::post(PATH).header(header::CONTENT_TYPE, "application/json");
        if let Some(value) = authorization {
            request = request.header(header::AUTHORIZATION, value);
        }
        let body = Body::from(w.token(w.asha, "oidc").to_string());
        let response = app.clone().oneshot(request.body(body)?).await?;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "{authorization:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_team_with_run_opens_no_session() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let team = Uuid::new_v4();
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'team', 't', 't')",
    )
    .bind(w.org)
    .bind(team)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    w.grant_run(team).await?;
    assert_eq!(
        ask(&app, &w.token(team, "oidc")).await?,
        refused("unknown_subject")
    );
    Ok(())
}

#[tokio::test]
async fn a_platform_token_with_run_is_allowed_and_any_other_proof_is_not() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let allowed = (StatusCode::OK, json!({ "allowed": true }));
    assert_eq!(ask(&app, &w.token(w.asha, "oidc")).await?, allowed);

    let statements = json!("spiffe://o/platformd/statements");
    let mut unproven = w.token(w.asha, "oidc");
    unproven["subject"] = json!({ "name": w.asha.to_string() });
    for body in [
        with(w.token(w.asha, "oidc"), "delegated_by", statements.clone()),
        // Without an install authority no certificate acts for anyone.
        with(w.token(w.asha, "mtls"), "delegated_by", statements),
        w.token(w.asha, "mtls"),
        w.token(w.asha, "basic"),
        unproven,
        w.token(Uuid::new_v4(), "oidc"),
        // The engine keeps the name as sent: only the form the platform writes is this principal.
        with(
            w.token(w.asha, "oidc"),
            "subject",
            json!({ "name": w.asha.to_string().to_uppercase(), "method": "oidc" }),
        ),
        with(
            w.token(w.asha, "oidc"),
            "subject",
            json!({ "name": "asha", "method": "oidc" }),
        ),
    ] {
        assert_eq!(
            ask(&app, &body).await?,
            refused("unknown_subject"),
            "{body}"
        );
    }

    for state in ["pending", "deactivated"] {
        let mut tx = w.db.store.organization(w.org).await?;
        sqlx::query("UPDATE principals SET state = $2 WHERE id = $1")
            .bind(w.asha)
            .bind(state)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        assert_eq!(
            ask(&app, &w.token(w.asha, "oidc")).await?,
            refused("unknown_subject"),
            "a {state} owner"
        );
    }
    assert!(
        w.records().await?.is_empty(),
        "none of these is a refused RUN"
    );
    Ok(())
}

#[tokio::test]
async fn this_installs_statements_certificate_acts_for_a_principal() -> TestResult {
    let w = world().await?;
    let base = std::env::temp_dir().join(format!("platformd-access-{}", Uuid::new_v4()));
    tokio::fs::create_dir(&base).await?;
    let dir = base.join("authority");
    let mut tx = w.db.store.cross_organization().await?;
    let install = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None)
        .await?
        .org_id
        .to_string();
    tx.commit().await?;
    let (made, _) = Authority::load_or_create(&dir, &install, SystemTime::now())?;
    let mut admin = w.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO install_settings (key, value, set_by) VALUES ('install_authority.root_sha256', $1, 'test')",
    )
    .bind(made.root_sha256()?)
    .execute(&mut admin)
    .await?;
    let authority = InstallAuthority::new(w.db.store.clone(), dir, Arc::new(Metrics::new()));
    let app = w.app("compute", Some(Arc::new(authority)))?;
    let by = |name: String| with(w.token(w.asha, "mtls"), "delegated_by", json!(name));
    let own = ask(
        &app,
        &by(made.program_uri(Program::Platformd, ROLE_STATEMENTS)),
    )
    .await;
    let other = ask(&app, &by(made.program_uri(Program::Platformd, "status"))).await;
    tokio::fs::remove_dir_all(&base).await?;
    assert_eq!(own?, (StatusCode::OK, json!({ "allowed": true })));
    assert_eq!(other?, refused("unknown_subject"));
    Ok(())
}

#[tokio::test]
async fn a_compute_asks_only_about_itself_while_its_member_lives() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let body = w.token(w.asha, "oidc");
    let other = format!(
        "{}/{}",
        WorkspaceId::from_uuid(w.ws),
        ComputeId::from_uuid(Uuid::new_v4())
    );
    let (status, answer) = ask(&app, &with(body.clone(), "compute_id", json!(other))).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "another compute: {answer}");
    let (status, answer) = ask(&w.app("collector", None)?, &body).await?;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a collector's token: {answer}"
    );

    w.exec(
        "UPDATE compute_members SET state = 'stopped', accepts_new = false \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        &[w.member],
    )
    .await?;
    let (status, answer) = ask(&app, &body).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "an ended member: {answer}");
    Ok(())
}

#[tokio::test]
async fn a_refused_run_is_recorded_with_the_token_the_program_named() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    w.mcp_token("j1", w.mira, 600).await?;
    room_in_the_minute().await;
    assert_eq!(
        ask(&app, &w.token(w.mira, "oidc")).await?,
        refused("no_run")
    );
    assert_eq!(
        ask(&app, &w.program(w.mira, "j1")).await?,
        refused("no_run")
    );
    // An organization admin sees the compute and has no `RUN`: denied, with the chain; the two above were hidden.
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $3)")
        .bind(w.org)
        .bind(w.mira)
        .bind(w.asha)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(
        ask(&app, &w.program(w.mira, "j1")).await?,
        refused("no_run")
    );
    let records = w.records().await?;
    let compute = ComputeId::from_uuid(w.compute).to_string();
    let person = PersonId::from_uuid(w.mira).to_string();
    assert_eq!(records.len(), 3, "{records:?}");
    for (principal, object, outcome, _, _, _) in &records {
        assert_eq!(principal, &person);
        assert_eq!(object, &compute);
        assert_eq!(outcome, "denied");
    }
    let reasons: Vec<_> = records.iter().map(|r| r.3.as_deref()).collect();
    assert_eq!(
        reasons,
        [
            Some("hidden_object"),
            Some("hidden_object"),
            Some("permission_denied")
        ]
    );
    let tokens: Vec<_> = records.iter().map(|r| (r.4.as_deref(), r.5)).collect();
    assert_eq!(
        tokens,
        [(None, false), (Some("j1"), false), (Some("j1"), true)]
    );
    let program = |reason| asked(reason, Some("j1"), Some(SHA256));
    assert_eq!(
        w.sessions().await?,
        [
            asked("hidden_object", None, None),
            program("hidden_object"),
            program("permission_denied")
        ]
    );

    w.grant_run(w.mira).await?;
    let (_, answer) = ask(&app, &w.token(w.mira, "oidc")).await?;
    assert_eq!(answer, json!({ "allowed": true }), "with the grant");
    assert_eq!(w.refusals(), ["{reason=\"no_run\"} 3"]);
    Ok(())
}

#[tokio::test]
async fn the_platform_mcp_opens_a_session_for_the_holder_of_a_live_token() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    w.mcp_token("j1", w.asha, 600).await?;
    w.mcp_token("old", w.asha, -1).await?;
    w.mcp_token("mira", w.mira, 600).await?;
    let body = w.program(w.asha, "j1");
    assert_eq!(
        ask(&app, &body).await?,
        (
            StatusCode::OK,
            json!({
                "allowed": true,
                "principal": {
                    "name": w.asha.to_string(),
                    "tenant": OrgId::from_uuid(w.org).to_string(),
                    "groups": [],
                    "role": "user",
                },
                "actor": CLIENT,
            })
        )
    );
    for (body, reason) in [
        (w.program(w.asha, "unknown"), "token_not_live"),
        (w.program(w.asha, "old"), "token_not_live"),
        (w.program(w.asha, "mira"), "token_not_live"),
        (
            with(body.clone(), "actor", json!("client-2")),
            "actor_mismatch",
        ),
        (
            with(
                body.clone(),
                "program",
                json!({ "name": "krishiv-dataplane/other", "sha256": SHA256 }),
            ),
            "program_not_allowed",
        ),
        (w.program(Uuid::new_v4(), "j1"), "unknown_subject"),
    ] {
        assert_eq!(ask(&app, &body).await?, refused(reason), "{body}");
    }
    for bad in [
        with(body.clone(), "jti", Value::Null),
        with(body.clone(), "delegated_by", json!("x")),
        with(w.token(w.asha, "oidc"), "actor", json!(CLIENT)),
        with(body.clone(), "session_id", json!("")),
        with(w.token(w.asha, "oidc"), "session_id", json!("")),
        with(body.clone(), "jti", json!("")),
        with(
            body.clone(),
            "program",
            json!({ "name": MCP, "sha256": "ab" }),
        ),
    ] {
        let (status, answer) = ask(&app, &bad).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {answer}");
    }

    w.exec(
        "INSERT INTO workspace_agent_settings (org_id, workspace_id, mcp_enabled) VALUES ($1, $2, false)",
        &[],
    )
    .await?;
    assert_eq!(
        ask(&app, &body).await?,
        refused("token_not_live"),
        "MCP is off in the workspace"
    );
    let refusal = |reason, jti| asked(reason, Some(jti), Some(SHA256));
    assert_eq!(
        w.sessions().await?,
        [
            refusal("token_not_live", "unknown"),
            refusal("token_not_live", "old"),
            refusal("token_not_live", "mira"),
            refusal("actor_mismatch", "j1"),
            refusal("token_not_live", "j1"),
        ],
        "asha's refusals; an unknown subject and another program leave none"
    );
    // One count for each refusal above; the allowed session and the bad requests count nothing.
    assert_eq!(
        w.refusals(),
        [
            "{reason=\"actor_mismatch\"} 1",
            "{reason=\"program_not_allowed\"} 1",
            "{reason=\"token_not_live\"} 4",
            "{reason=\"unknown_subject\"} 1",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_principal_of_another_organization_is_unknown() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let (org, stranger) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = w.db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'p', 'p')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, 'person', 'zoe', 'zoe', 'zoe@x', 'zoe@x', 'active')",
    )
    .bind(org)
    .bind(stranger)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    for body in [w.token(stranger, "oidc"), w.program(stranger, "j1")] {
        assert_eq!(
            ask(&app, &body).await?,
            refused("unknown_subject"),
            "{body}"
        );
    }
    assert!(w.records().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_token_refusal_is_recorded_for_its_principal_and_its_repeats_are_counted() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    w.mcp_token("j1", w.asha, 600).await?;
    room_in_the_minute().await;
    let mismatch = with(w.program(w.asha, "j1"), "actor", json!("client-2"));
    assert_eq!(ask(&app, &mismatch).await?, refused("actor_mismatch"));
    let dead = w.program(w.asha, "gone");
    assert_eq!(ask(&app, &dead).await?, refused("token_not_live"));
    assert_eq!(
        w.sessions().await?,
        [
            asked("actor_mismatch", Some("j1"), Some(SHA256)),
            asked("token_not_live", Some("gone"), Some(SHA256)),
        ]
    );
    let person = PersonId::from_uuid(w.asha).to_string();
    let compute = ComputeId::from_uuid(w.compute).to_string();
    for (principal, object, outcome, _, _, chain) in w.records().await? {
        assert_eq!(
            (principal, object, outcome.as_str(), chain),
            (person.clone(), compute.clone(), "denied", false)
        );
    }

    // Ten identical denials a minute are written, the later ones only counted (the audit's own rule).
    for _ in 0..12 {
        assert_eq!(ask(&app, &dead).await?, refused("token_not_live"));
    }
    let dead_records = w
        .sessions()
        .await?
        .iter()
        .filter(|r| r.0.as_deref() == Some("token_not_live"))
        .count();
    assert_eq!(dead_records, 10);
    assert_eq!(
        w.refusals(),
        [
            "{reason=\"actor_mismatch\"} 1",
            "{reason=\"token_not_live\"} 13"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_token_is_live_only_for_a_person_of_its_own_living_workspace() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let service = Uuid::new_v4();
    let (other, label) = (Uuid::new_v4(), format!("l{}", Uuid::new_v4().simple()));
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', 'sv', 'sv')",
    )
    .bind(w.org)
    .bind(service)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'v', 'v', $3, 'local')",
    )
    .bind(w.org)
    .bind(other)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    w.mcp_token("service", service, 600).await?;
    w.mcp_token("j1", w.asha, 600).await?;
    let mut tx = w.db.store.workspace(w.org, other).await?;
    sqlx::query(
        "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, issued_at, expires_at) \
         VALUES ($1, $2, 'elsewhere', $3, $4, now(), now() + interval '10 minutes')",
    )
    .bind(w.org)
    .bind(other)
    .bind(w.asha)
    .bind(CLIENT)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    for body in [
        w.program(service, "service"),
        w.program(w.asha, "elsewhere"),
    ] {
        assert_eq!(ask(&app, &body).await?, refused("token_not_live"), "{body}");
    }
    let (_, answer) = ask(&app, &w.program(w.asha, "j1")).await?;
    assert_eq!(answer["allowed"], true, "the workspace's own token");

    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE workspaces SET deleted_at = now() WHERE id = $1")
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(
        ask(&app, &w.program(w.asha, "j1")).await?,
        refused("token_not_live"),
        "a deleted workspace"
    );
    Ok(())
}

#[tokio::test]
async fn a_refusal_that_cannot_be_recorded_is_503() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let mut admin = w.db.connect_admin().await?;
    let days: Vec<String> = sqlx::query_scalar(
        "SELECT inhrelid::regclass::text FROM pg_inherits WHERE inhparent = 'audit_records'::regclass",
    )
    .fetch_all(&mut admin)
    .await?;
    for day in days {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE audit_records DETACH PARTITION {day}"
        )))
        .execute(&mut admin)
        .await?;
    }
    for body in [w.token(w.mira, "oidc"), w.program(w.asha, "gone")] {
        let (status, answer) = ask(&app, &body).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}: {answer}");
    }
    assert!(
        w.refusals().is_empty(),
        "no answer was given, so none is counted"
    );
    Ok(())
}

// The grants of a session (`ai-gateway.md` section 4.0).

const RENEW: &str = "/internal/compute/v1/session-grants:renew";
const CLOSE: &str = "/internal/compute/v1/session-grants:close";
const SESSION: &str = "sess-0123456789abcdefgh";

/// The answer to a renewal of the grant `id`, or to its close; `Null` for an empty body.
async fn post(
    app: &Router,
    path: &str,
    body: &Value,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = HttpRequest::post(path)
        .header(header::AUTHORIZATION, "Bearer good")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 16).await?;
    if body.is_empty() {
        return Ok((status, Value::Null));
    }
    Ok((status, serde_json::from_slice(&body)?))
}

/// `body`, asking for a grant of [`SESSION`].
fn granting(body: Value) -> Value {
    with(
        with(body, "session_id", json!(SESSION)),
        "grant",
        json!(true),
    )
}

/// The id of the grant in an allowed answer.
fn grant_id((status, answer): (StatusCode, Value)) -> Result<String, String> {
    let id = answer["grant"]["id"].as_str();
    match id {
        Some(id) if status == StatusCode::OK && answer["allowed"] == json!(true) => {
            Ok(id.to_owned())
        }
        _ => Err(format!("no grant: {status} {answer}")),
    }
}

/// The status, `allowed` and `reason` of an answer.
fn outcome((status, answer): &(StatusCode, Value)) -> (u16, Option<bool>, Option<&str>) {
    (
        status.as_u16(),
        answer["allowed"].as_bool(),
        answer["reason"].as_str(),
    )
}

const ALLOWED: (u16, Option<bool>, Option<&str>) = (200, Some(true), None);

const fn denied(reason: &str) -> (u16, Option<bool>, Option<&str>) {
    (200, Some(false), Some(reason))
}

impl World {
    fn person(&self, id: Uuid) -> Value {
        json!({
            "name": id.to_string(),
            "tenant": OrgId::from_uuid(self.org).to_string(),
            "groups": [],
            "role": "user",
        })
    }

    fn renewal(&self, principal: Uuid, id: &str) -> Value {
        json!({
            "compute_id": self.compute_id(),
            "session_id": SESSION,
            "grant_id": id,
            "subject": { "name": principal.to_string() },
        })
    }

    fn closing(&self) -> Value {
        json!({ "compute_id": self.compute_id(), "session_id": SESSION })
    }

    /// Moves the last renewal of every grant a day and a minute back.
    async fn a_day_later(&self) -> TestResult {
        self.exec(
            "UPDATE session_grants SET renewed_at = renewed_at - interval '24 hours 1 minute' \
             WHERE org_id = $1 AND workspace_id = $2",
            &[],
        )
        .await
    }

    /// The `session.changed` events in the order they were written: the subject, `seq`, the actor and the data
    /// without `at`.
    async fn events(&self) -> Result<Vec<(Uuid, i64, Value, Value)>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        let rows: Vec<(Uuid, i64, String, String)> = sqlx::query_as(
            "SELECT subject_id, seq, actor::text, data::text FROM outbox \
             WHERE workspace_id = $1 AND type = 'session.changed' ORDER BY id",
        )
        .bind(self.ws)
        .fetch_all(&mut admin)
        .await?;
        rows.into_iter()
            .map(|(subject, seq, actor, data)| {
                let mut data: Value = serde_json::from_str(&data)?;
                let at = data.as_object_mut().and_then(|d| d.remove("at"));
                let at = at.as_ref().and_then(Value::as_str).ok_or("no `at`")?;
                at.parse::<jiff::Timestamp>()?;
                Ok((subject, seq, serde_json::from_str(&actor)?, data))
            })
            .collect()
    }

    /// The data of [`SESSION`]'s event for asha.
    fn changed(&self, state: &str, reason: Option<&str>) -> Value {
        json!({
            "compute_id": self.compute.to_string(),
            "member_id": self.member.to_string(),
            "session_id": SESSION,
            "person_id": self.asha.to_string(),
            "client": null,
            "state": state,
            "reason": reason,
        })
    }

    /// Runs the sweep of old grants to its end.
    async fn sweep(&self) -> TestResult {
        let sweep = ExpiredSessionGrants::with_batch(1);
        for _ in 0..5 {
            let mut tx = self.db.store.cross_organization().await?;
            let step = sweep.run(&mut tx, jiff::Timestamp::now()).await?;
            tx.commit().await?;
            if matches!(step, Step::Done) {
                return Ok(());
            }
        }
        Err("the sweep does not end".into())
    }

    async fn hashes(&self) -> Result<Vec<Vec<u8>>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(
            sqlx::query_scalar("SELECT id_sha256 FROM session_grants WHERE workspace_id = $1")
                .bind(self.ws)
                .fetch_all(&mut admin)
                .await?,
        )
    }
}

#[tokio::test]
async fn a_grant_is_opened_renewed_and_closed() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let open = with(
        granting(w.token(w.asha, "oidc")),
        "acting_app",
        json!("app-7"),
    );
    let first = ask(&app, &open).await?;
    let id = grant_id(first.clone())?;
    assert_eq!(id.len(), 43);
    let answer = json!({
        "allowed": true,
        "principal": w.person(w.asha),
        "acting_app": "app-7",
        "grant": { "id": id, "lifetime_seconds": 600 },
    });
    assert_eq!(first.1, answer);
    let hash = <sha2::Sha256 as sha2::Digest>::digest(&id).to_vec();
    assert_eq!(w.hashes().await?, [hash], "only the hash is kept");

    let renewal = with(w.renewal(w.asha, &id), "acting_app", json!("app-7"));
    for _ in 0..2 {
        assert_eq!(
            post(&app, RENEW, &renewal).await?,
            (StatusCode::OK, answer.clone()),
            "a renewal keeps the id and can be repeated"
        );
    }

    // Opened again: the new grant replaces the first at once.
    let second = grant_id(ask(&app, &open).await?)?;
    assert_ne!(second, id);
    let old = post(&app, RENEW, &renewal).await?;
    assert_eq!(outcome(&old), denied("unknown_grant"));
    assert_eq!(old.1["principal"], w.person(w.asha));
    assert_eq!(old.1["acting_app"], "app-7");
    assert_eq!(old.1.get("grant"), None);
    let renewal = with(renewal, "grant_id", json!(second));
    assert_eq!(outcome(&post(&app, RENEW, &renewal).await?), ALLOWED);

    // The close needs no grant id, ends the session's grant whichever it names, and can be repeated.
    for body in [with(w.closing(), "grant_id", json!(id)), w.closing()] {
        assert_eq!(
            post(&app, CLOSE, &body).await?,
            (StatusCode::NO_CONTENT, Value::Null)
        );
    }
    assert_eq!(
        outcome(&post(&app, RENEW, &renewal).await?),
        denied("unknown_grant"),
        "a closed grant"
    );
    for unknown in ["nobody-knows-this-session", "short"] {
        let body = with(w.closing(), "session_id", json!(unknown));
        assert_eq!(post(&app, CLOSE, &body).await?.0, StatusCode::NO_CONTENT);
    }
    // The two refused renewals are counted; the allowed ones are not.
    assert_eq!(w.refusals(), ["{reason=\"unknown_grant\"} 2"]);
    Ok(())
}

#[tokio::test]
async fn a_grant_belongs_to_one_binding() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    w.grant_run(w.mira).await?;
    let open = granting(w.token(w.asha, "oidc"));
    let id = grant_id(ask(&app, &open).await?)?;
    let renewal = w.renewal(w.asha, &id);
    // The renewal with an actor below is refused for the binding, not for the sign-in.
    w.sign_in(w.asha, CLIENT_UUID).await?;
    for other in [
        w.renewal(w.mira, &id),
        with(renewal.clone(), "actor", json!(CLIENT)),
        with(renewal.clone(), "delegated_by", json!("spiffe://o/x")),
        with(renewal.clone(), "acting_app", json!("app-7")),
        with(
            renewal.clone(),
            "session_id",
            json!("another-session-of-this-member"),
        ),
        with(renewal.clone(), "grant_id", json!("nonsense")),
    ] {
        assert_eq!(
            outcome(&post(&app, RENEW, &other).await?),
            denied("unknown_grant"),
            "{other}"
        );
    }
    for other in [
        granting(w.token(w.mira, "oidc")),
        with(open.clone(), "acting_app", json!("app-7")),
    ] {
        assert_eq!(ask(&app, &other).await?.0, StatusCode::CONFLICT, "{other}");
    }
    assert_eq!(
        outcome(&post(&app, RENEW, &renewal).await?),
        ALLOWED,
        "a conflict changes nothing"
    );

    w.a_day_later().await?;
    assert_eq!(
        outcome(&post(&app, RENEW, &renewal).await?),
        denied("unknown_grant"),
        "a day after its last renewal"
    );
    grant_id(ask(&app, &granting(w.token(w.mira, "oidc"))).await?)?;
    Ok(())
}

#[tokio::test]
async fn a_program_sessions_token_is_checked_until_its_grant_is_known() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    w.mcp_token("j1", w.asha, 600).await?;
    w.mcp_token("old", w.asha, -1).await?;
    w.sign_in(w.asha, CLIENT_UUID).await?;
    let live = granting(w.program(w.asha, "j1"));
    let ended = granting(w.program(w.asha, "old"));
    let refusal = ask(&app, &ended).await?;
    assert_eq!(
        refusal.1,
        json!({
            "allowed": false,
            "reason": "token_not_live",
            "principal": w.person(w.asha),
            "actor": CLIENT,
        })
    );
    let first = ask(&app, &live).await?;
    assert_eq!(first.1["actor"], CLIENT);
    let id = grant_id(first)?;
    let renewal = with(w.renewal(w.asha, &id), "actor", json!(CLIENT));
    assert_eq!(outcome(&post(&app, RENEW, &renewal).await?), ALLOWED);
    grant_id(ask(&app, &ended).await?)?;

    post(&app, CLOSE, &w.closing()).await?;
    assert_eq!(
        outcome(&ask(&app, &ended).await?),
        denied("token_not_live"),
        "after the close"
    );
    grant_id(ask(&app, &live).await?)?;
    w.a_day_later().await?;
    assert_eq!(
        outcome(&ask(&app, &ended).await?),
        denied("token_not_live"),
        "a day later"
    );
    Ok(())
}

/// A session of kind `program` lasts as long as the person's sign-in to the client, with MCP on.
#[tokio::test]
async fn a_program_session_ends_with_the_sign_in_to_its_client() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    w.mcp_token("j1", w.asha, 600).await?;
    w.sign_in(w.asha, CLIENT_UUID).await?;
    // Neither another person's sign-in nor one to another client counts below.
    w.sign_in(w.mira, CLIENT_UUID).await?;
    w.sign_in(w.asha, Uuid::from_u128(2)).await?;
    let open = granting(w.program(w.asha, "j1"));
    let id = grant_id(ask(&app, &open).await?)?;
    let renewal = with(w.renewal(w.asha, &id), "actor", json!(CLIENT));
    assert_eq!(outcome(&post(&app, RENEW, &renewal).await?), ALLOWED);

    for (what, end, again) in [
        (
            "MCP is off",
            "INSERT INTO workspace_agent_settings (org_id, workspace_id, mcp_enabled) \
             SELECT $1, $2, false WHERE $3::uuid IS NOT NULL AND $4::uuid IS NOT NULL",
            "UPDATE workspace_agent_settings SET mcp_enabled = true \
             WHERE org_id = $1 AND workspace_id = $2 AND $3::uuid IS NOT NULL AND $4::uuid IS NOT NULL",
        ),
        (
            "the sign-in has run out",
            "UPDATE oauth_consents SET expires_at = now() - interval '1 second' \
             WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3 AND client_id = $4",
            "UPDATE oauth_consents SET expires_at = now() + interval '1 day' \
             WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3 AND client_id = $4",
        ),
        (
            "the code was never redeemed",
            "UPDATE oauth_consents SET redeemed_at = NULL \
             WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3 AND client_id = $4",
            "UPDATE oauth_consents SET redeemed_at = now() \
             WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3 AND client_id = $4",
        ),
    ] {
        w.exec(end, &[w.asha, CLIENT_UUID]).await?;
        for answer in [post(&app, RENEW, &renewal).await?, ask(&app, &open).await?] {
            assert_eq!(outcome(&answer), denied("token_not_live"), "{what}");
            assert_eq!(answer.1["principal"], w.person(w.asha), "{what}");
        }
        w.exec(again, &[w.asha, CLIENT_UUID]).await?;
        assert_eq!(
            outcome(&post(&app, RENEW, &renewal).await?),
            ALLOWED,
            "not any more: {what}"
        );
    }

    w.exec(
        "DELETE FROM oauth_consents \
         WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3 AND client_id = $4",
        &[w.asha, CLIENT_UUID],
    )
    .await?;
    for answer in [post(&app, RENEW, &renewal).await?, ask(&app, &open).await?] {
        assert_eq!(
            outcome(&answer),
            denied("token_not_live"),
            "the sign-in was ended"
        );
    }
    // Each refused renewal is recorded too: it names no token and no program.
    let mut renewals = asked("token_not_live", None, None);
    renewals.2 = Some(SESSION.to_owned());
    let recorded = w.sessions().await?;
    assert_eq!(recorded.iter().filter(|r| **r == renewals).count(), 4);
    Ok(())
}

/// The token of a known session is not checked, so no record names it.
#[tokio::test]
async fn a_known_sessions_refusal_names_no_token() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    w.grant_run(w.mira).await?;
    w.mcp_token("j1", w.mira, 600).await?;
    w.sign_in(w.mira, CLIENT_UUID).await?;
    grant_id(ask(&app, &granting(w.program(w.mira, "j1"))).await?)?;
    room_in_the_minute().await;
    w.exec(
        "DELETE FROM grants WHERE org_id = $1 AND workspace_id = $2 AND grantee_id = $3",
        &[w.mira],
    )
    .await?;
    let again = granting(w.program(w.mira, "a-token-nobody-issued"));
    assert_eq!(outcome(&ask(&app, &again).await?), denied("no_run"));
    let first = with(
        granting(w.program(w.mira, "j1")),
        "session_id",
        json!("a-session-mira-never-opened"),
    );
    assert_eq!(outcome(&ask(&app, &first).await?), denied("no_run"));
    let tokens: Vec<_> = w.records().await?.into_iter().map(|r| r.4).collect();
    assert_eq!(tokens, [None, Some("j1".to_owned())]);
    Ok(())
}

#[tokio::test]
async fn a_renewal_decides_run_again_and_records_a_refusal() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    w.grant_run(w.mira).await?;
    let open = granting(w.token(w.mira, "oidc"));
    let id = grant_id(ask(&app, &open).await?)?;
    let renewal = w.renewal(w.mira, &id);
    assert!(w.records().await?.is_empty());
    room_in_the_minute().await;

    w.exec(
        "DELETE FROM grants WHERE org_id = $1 AND workspace_id = $2 AND grantee_id = $3",
        &[w.mira],
    )
    .await?;
    let lost = post(&app, RENEW, &renewal).await?;
    assert_eq!(outcome(&lost), denied("no_run"));
    assert_eq!(lost.1["principal"], w.person(w.mira));
    assert_eq!(outcome(&ask(&app, &open).await?), denied("no_run"));
    let records = w.records().await?;
    assert_eq!(records.len(), 2, "{records:?}");
    let person = PersonId::from_uuid(w.mira).to_string();
    assert!(records.iter().all(|r| r.0 == person && r.2 == "denied"));
    assert!(!format!("{records:?}").contains(&id));

    w.exec(
        "DELETE FROM workspace_members WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3",
        &[w.mira],
    )
    .await?;
    for answer in [post(&app, RENEW, &renewal).await?, ask(&app, &open).await?] {
        assert_eq!(
            outcome(&answer),
            denied("deactivated"),
            "left the workspace"
        );
    }
    let never = with(open, "session_id", json!("a-session-mira-never-opened"));
    assert_eq!(outcome(&ask(&app, &never).await?), denied("no_run"));
    Ok(())
}

#[tokio::test]
async fn an_ended_principal_is_deactivated_with_a_grant_only() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let open = granting(w.token(w.asha, "oidc"));
    let id = grant_id(ask(&app, &open).await?)?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE id = $1")
        .bind(w.asha)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    room_in_the_minute().await;
    for answer in [
        ask(&app, &open).await?,
        post(&app, RENEW, &w.renewal(w.asha, &id)).await?,
        // The state comes before the grant.
        post(&app, RENEW, &w.renewal(w.asha, "nonsense")).await?,
    ] {
        assert_eq!(outcome(&answer), denied("deactivated"));
        assert_eq!(answer.1["principal"], w.person(w.asha));
    }
    let records = w.records().await?;
    assert_eq!(records.len(), 2, "one for each renewal: {records:?}");
    let person = PersonId::from_uuid(w.asha).to_string();
    assert!(records.iter().all(|r| r.0 == person && r.2 == "denied"));
    assert_eq!(
        ask(&app, &w.token(w.asha, "oidc")).await?,
        refused("unknown_subject"),
        "without a grant"
    );
    let nobody = Uuid::new_v4();
    for answer in [
        ask(&app, &granting(w.token(nobody, "oidc"))).await?,
        post(&app, RENEW, &w.renewal(nobody, &id)).await?,
    ] {
        assert_eq!(answer, refused("unknown_subject"));
    }
    Ok(())
}

#[tokio::test]
async fn the_grant_routes_refuse_a_malformed_request_and_another_compute() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let open = granting(w.token(w.asha, "oidc"));
    for bad in [
        with(open.clone(), "session_id", json!("s1")),
        with(open.clone(), "session_id", json!("a".repeat(65))),
        with(
            open.clone(),
            "session_id",
            json!("a session id with spaces"),
        ),
        with(open.clone(), "acting_app", json!("")),
        with(open.clone(), "acting_app", json!("a\nb")),
        with(open.clone(), "acting_app", json!("a".repeat(2049))),
        with(w.token(w.asha, "oidc"), "acting_app", json!("app-7")),
    ] {
        let (status, answer) = ask(&app, &bad).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {answer}");
    }
    let renewal = w.renewal(w.asha, "x");
    let bad = with(renewal.clone(), "session_id", json!("s1"));
    assert_eq!(post(&app, RENEW, &bad).await?.0, StatusCode::BAD_REQUEST);

    let other = format!(
        "{}/{}",
        WorkspaceId::from_uuid(w.ws),
        ComputeId::from_uuid(Uuid::new_v4())
    );
    let collector = w.app("collector", None)?;
    for (path, body) in [(PATH, open), (RENEW, renewal), (CLOSE, w.closing())] {
        let elsewhere = with(body.clone(), "compute_id", json!(other));
        assert_eq!(
            post(&app, path, &elsewhere).await?.0,
            StatusCode::FORBIDDEN,
            "{path}: another compute"
        );
        assert_eq!(
            post(&collector, path, &body).await?.0,
            StatusCode::FORBIDDEN,
            "{path}: a collector"
        );
    }
    assert!(w.hashes().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_sweep_deletes_the_grants_not_renewed_for_a_day() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let open = granting(w.token(w.asha, "oidc"));
    for session in ["the-first-old-session-id", "the-second-old-session-id"] {
        grant_id(ask(&app, &with(open.clone(), "session_id", json!(session))).await?)?;
    }
    w.a_day_later().await?;
    let id = grant_id(ask(&app, &open).await?)?;

    w.sweep().await?;
    let kept = <sha2::Sha256 as sha2::Digest>::digest(&id).to_vec();
    assert_eq!(w.hashes().await?, [kept]);
    Ok(())
}

#[tokio::test]
async fn a_session_says_once_that_it_opened_and_once_that_it_closed() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let open = granting(w.token(w.asha, "oidc"));
    let id = grant_id(ask(&app, &open).await?)?;
    post(&app, RENEW, &w.renewal(w.asha, &id)).await?;
    grant_id(ask(&app, &open).await?)?;
    let person = json!({ "principal_id": w.asha.to_string() });
    let system = json!({ "system": "computes" });
    let events = w.events().await?;
    let subject = events.first().ok_or("no event")?.0;
    let opened = (subject, 1, person.clone(), w.changed("opened", None));
    assert_eq!(
        events,
        std::slice::from_ref(&opened),
        "a renewal and a new grant say nothing"
    );

    for _ in 0..2 {
        post(&app, CLOSE, &w.closing()).await?;
    }
    let closed = w.changed("closed", Some("client"));
    let closed = (subject, 2, system.clone(), closed);
    assert_eq!(w.events().await?, [opened.clone(), closed.clone()]);

    // Opened again after its close, then swept a day later; a second sweep finds nothing.
    grant_id(ask(&app, &open).await?)?;
    w.a_day_later().await?;
    w.sweep().await?;
    w.sweep().await?;
    let again = (subject, 3, person, w.changed("opened", None));
    let expired = (subject, 4, system, w.changed("closed", Some("expired")));
    assert_eq!(w.events().await?, [opened, closed, again, expired]);
    Ok(())
}

#[tokio::test]
async fn an_expired_sessions_id_opened_again_is_another_session() -> TestResult {
    let w = world().await?;
    let app = w.app("compute", None)?;
    let open = granting(w.token(w.asha, "oidc"));
    grant_id(ask(&app, &open).await?)?;
    w.a_day_later().await?;
    grant_id(ask(&app, &open).await?)?;
    let events = w.events().await?;
    let said: Vec<_> = events
        .iter()
        .map(|e| (e.1, e.3["state"].as_str(), e.3["reason"].as_str()))
        .collect();
    assert_eq!(
        said,
        [
            (1, Some("opened"), None),
            (2, Some("closed"), Some("expired")),
            (1, Some("opened"), None),
        ]
    );
    assert_eq!(events[0].0, events[1].0);
    assert_ne!(events[1].0, events[2].0);

    // A closed session that is swept has said its end.
    post(&app, CLOSE, &w.closing()).await?;
    w.a_day_later().await?;
    w.sweep().await?;
    assert_eq!(w.events().await?.len(), 4);
    assert!(w.hashes().await?.is_empty());
    Ok(())
}

const GATEWAY: &str = "/internal/compute/v1/identity/gateway-token";
const QUERY: &str = "01980000-0000-7000-8000-000000000001";

/// A folder for a signer's keys, removed at the end.
struct KeyDir(PathBuf);

impl KeyDir {
    fn new() -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!("platformd-gateway-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        Ok(Self(dir))
    }
}

impl Drop for KeyDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A `token.gateway` record: the principal, the outcome, the reason, the compute, the session, the query, and the
/// whole row as text.
type Exchanged = (
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
);

impl World {
    /// The listener for a token of `member`, with a signer when `signs`.
    fn signing_app(&self, member: Uuid, signs: bool) -> Result<Router, Box<dyn Error>> {
        let slot = SignerSlot::default();
        if signs {
            let dir = KeyDir::new()?;
            let (signer, _) = Signer::load_or_create(&dir.0, SystemTime::now())?;
            slot.put(Arc::new(signer));
        }
        let verifier = Fixed(json!({
            "aud": COMPUTE_INTERNAL_AUDIENCE,
            "kind": "compute",
            "member_id": member,
            "workspace_id": self.ws,
            "org_id": self.org,
        }));
        let exchange = Exchange {
            store: self.db.store.clone(),
            keys: PlatformKeys::new(),
            signer: slot,
            issuer: Arc::from("http://127.0.0.1:7400"),
            limits: Arc::new(ActAsLimits::default()),
            metrics: Arc::new(Metrics::new()),
        };
        Ok(router_with_exchange(
            &self.db.store,
            verifier,
            FrameConfig::default(),
            exchange,
        )?)
    }

    fn exchange(&self, id: &str) -> Value {
        json!({
            "compute_id": self.compute_id(),
            "session_id": SESSION,
            "grant_id": id,
            "query_id": QUERY,
            "lifetime_seconds": 60,
        })
    }

    /// The `token.gateway` records, oldest first.
    async fn exchanges(&self) -> Result<Vec<Exchanged>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_as(
            "SELECT principal_id, outcome, reason_class, compute_id, session_id, query_id, r::text \
             FROM audit_records r WHERE workspace_id = $1 AND action = 'token.gateway' ORDER BY at, id",
        )
        .bind(self.ws)
        .fetch_all(&mut admin)
        .await?)
    }

    /// Exchanges `id` and checks that the answer is a final refusal for `reason`, with one record more.
    async fn refuses(&self, app: &Router, id: &str, reason: &str) -> TestResult {
        let before = self.exchanges().await?.len();
        let (status, answer) = post(app, GATEWAY, &self.exchange(id)).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{reason}: {answer}");
        assert_eq!(answer["error"]["details"], json!({ "reason": reason }));
        let records = self.exchanges().await?;
        assert_eq!(records.len(), before + 1, "{reason}: {records:?}");
        let last = records
            .iter()
            .filter(|r| r.1 == "denied" && r.2.as_deref() == Some(reason))
            .count();
        assert!(last > 0, "{reason}: {records:?}");
        assert!(!format!("{records:?}").contains(id), "{reason}: the grant");
        Ok(())
    }
}

/// The claims of a token, unverified.
fn claims_of(token: &str) -> Result<Value, Box<dyn Error>> {
    let payload = token.split('.').nth(1).ok_or("no payload")?;
    Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?)
}

#[tokio::test]
async fn a_live_grant_gives_a_gateway_token_and_one_record() -> TestResult {
    let w = world().await?;
    let app = w.signing_app(w.member, true)?;
    let id = grant_id(ask(&app, &granting(w.token(w.asha, "oidc"))).await?)?;
    let request = HttpRequest::post(GATEWAY)
        .header(header::AUTHORIZATION, "Bearer good")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(w.exchange(&id).to_string()))?;
    let response = app.clone().oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CACHE_CONTROL)
            .ok_or("no Cache-Control")?,
        "no-store"
    );
    let answer: Value = serde_json::from_slice(&to_bytes(response.into_body(), 1 << 16).await?)?;
    assert_eq!(answer["expires_in_seconds"], 60);
    let token = answer["token"].as_str().ok_or("no token")?;
    let claims = claims_of(token)?;
    let workspace = WorkspaceId::from_uuid(w.ws);
    assert_eq!(claims["aud"], format!("krishiv:ws:{workspace}:gateway"));
    assert_eq!(claims["principal_kind"], "person");
    assert!(claims.get("actor").is_none() && claims.get("delegated_by").is_none());

    let records = w.exchanges().await?;
    let [record] = records.as_slice() else {
        return Err(format!("not one record: {records:?}").into());
    };
    assert_eq!(
        record.0,
        Some(PersonId::from_uuid(w.asha).to_string()),
        "the principal"
    );
    assert_eq!((record.1.as_str(), &record.2), ("allowed", &None));
    let compute = ComputeId::from_uuid(w.compute).to_string();
    assert_eq!(record.3.as_deref(), Some(compute.as_str()));
    assert_eq!(record.4.as_deref(), Some(SESSION));
    assert_eq!(record.5.as_deref(), Some(QUERY));
    assert!(!record.6.contains(&id) && !record.6.contains(token));
    assert!(w.records().await?.is_empty(), "no `compute.run` record");

    let long = with(w.exchange(&id), "lifetime_seconds", json!(86_400));
    let (status, answer) = post(&app, GATEWAY, &long).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["expires_in_seconds"], 900, "the limit");
    Ok(())
}

#[tokio::test]
async fn a_program_sessions_gateway_token_names_who_acts() -> TestResult {
    let w = world().await?;
    let app = w.signing_app(w.member, true)?;
    w.mcp_token("j1", w.asha, 600).await?;
    w.sign_in(w.asha, CLIENT_UUID).await?;
    let id = grant_id(ask(&app, &granting(w.program(w.asha, "j1"))).await?)?;
    w.exec(
        "UPDATE session_grants SET delegated_by = 'spiffe://o/platformd/mcp' \
         WHERE org_id = $1 AND workspace_id = $2",
        &[],
    )
    .await?;
    let (status, answer) = post(&app, GATEWAY, &w.exchange(&id)).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let claims = claims_of(answer["token"].as_str().ok_or("no token")?)?;
    assert_eq!(claims["actor"], CLIENT);
    assert_eq!(claims["delegated_by"], "spiffe://o/platformd/mcp");

    w.exec(
        "UPDATE oauth_consents SET expires_at = now() - interval '1 second' \
         WHERE org_id = $1 AND workspace_id = $2",
        &[],
    )
    .await?;
    w.refuses(&app, &id, "token_not_live").await
}

#[tokio::test]
async fn an_exchange_decides_again_each_time() -> TestResult {
    let w = world().await?;
    let app = w.signing_app(w.member, true)?;
    w.grant_run(w.mira).await?;
    let id = grant_id(ask(&app, &granting(w.token(w.mira, "oidc"))).await?)?;
    let ok = post(&app, GATEWAY, &w.exchange(&id)).await?;
    assert_eq!(ok.0, StatusCode::OK, "{}", ok.1);
    w.exec(
        "DELETE FROM grants WHERE org_id = $1 AND workspace_id = $2 AND grantee_id = $3",
        &[w.mira],
    )
    .await?;
    w.refuses(&app, &id, "no_run").await?;
    w.exec(
        "DELETE FROM workspace_members WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3",
        &[w.mira],
    )
    .await?;
    w.refuses(&app, &id, "deactivated").await?;
    assert!(w.records().await?.is_empty(), "no `compute.run` record");
    Ok(())
}

#[tokio::test]
async fn an_old_grant_asks_for_a_renewal_and_then_ends() -> TestResult {
    let w = world().await?;
    let app = w.signing_app(w.member, true)?;
    let id = grant_id(ask(&app, &granting(w.token(w.asha, "oidc"))).await?)?;
    w.exec(
        "UPDATE session_grants SET renewed_at = renewed_at - interval '11 minutes' \
         WHERE org_id = $1 AND workspace_id = $2",
        &[],
    )
    .await?;
    let (status, answer) = post(&app, GATEWAY, &w.exchange(&id)).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    let records = w.exchanges().await?;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].2.as_deref(), Some("grant_not_renewed"));

    let renewed = post(&app, RENEW, &w.renewal(w.asha, &id)).await?;
    assert_eq!(outcome(&renewed), ALLOWED);
    let again = post(&app, GATEWAY, &w.exchange(&id)).await?;
    assert_eq!(again.0, StatusCode::OK, "after a renewal: {}", again.1);

    w.a_day_later().await?;
    w.refuses(&app, &id, "unknown_grant").await
}

#[tokio::test]
async fn a_gateway_token_needs_the_members_own_open_grant() -> TestResult {
    let w = world().await?;
    let app = w.signing_app(w.member, true)?;
    let id = grant_id(ask(&app, &granting(w.token(w.asha, "oidc"))).await?)?;
    w.refuses(&app, "nonsense", "unknown_grant").await?;
    let unnamed = w.exchanges().await?;
    assert!(unnamed.iter().all(|r| r.0.is_none()), "{unnamed:?}");

    let other = Uuid::new_v4();
    w.exec(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
         accepts_new, address) VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, '127.0.0.1:15004')",
        &[other, w.compute],
    )
    .await?;
    w.refuses(&w.signing_app(other, true)?, &id, "unknown_grant")
        .await?;

    let body = w.exchange(&id);
    let collector = post(&w.app("collector", None)?, GATEWAY, &body).await?;
    assert_eq!(collector.0, StatusCode::FORBIDDEN, "{}", collector.1);
    let request = HttpRequest::post(GATEWAY)
        .header(header::AUTHORIZATION, "Bearer a-persons-token")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))?;
    let person = app.clone().oneshot(request).await?;
    assert_eq!(person.status(), StatusCode::UNAUTHORIZED);

    post(&app, CLOSE, &w.closing()).await?;
    w.refuses(&app, &id, "unknown_grant").await
}

#[tokio::test]
async fn an_exchange_that_cannot_be_decided_or_signed_writes_nothing() -> TestResult {
    let w = world().await?;
    let app = w.signing_app(w.member, true)?;
    let id = grant_id(ask(&app, &granting(w.token(w.asha, "oidc"))).await?)?;
    let body = w.exchange(&id);
    for bad in [
        with(body.clone(), "session_id", json!("s1")),
        with(body.clone(), "query_id", json!("")),
        with(body.clone(), "query_id", json!("a b")),
        with(body.clone(), "query_id", json!("a".repeat(129))),
        with(body.clone(), "lifetime_seconds", json!(0)),
    ] {
        let (status, answer) = post(&app, GATEWAY, &bad).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {answer}");
    }
    let elsewhere = format!(
        "{}/{}",
        WorkspaceId::from_uuid(w.ws),
        ComputeId::from_uuid(Uuid::new_v4())
    );
    let elsewhere = with(body.clone(), "compute_id", json!(elsewhere));
    let (status, answer) = post(&app, GATEWAY, &elsewhere).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "another compute: {answer}");
    let unsigned = post(&w.signing_app(w.member, false)?, GATEWAY, &body).await?;
    assert_eq!(unsigned.0, StatusCode::SERVICE_UNAVAILABLE);
    assert!(w.exchanges().await?.is_empty());
    Ok(())
}
