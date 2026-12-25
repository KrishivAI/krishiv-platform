// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /internal/compute/v1/access:check` on the compute-internal listener (ACC-1; Postgres): who may open a
//! session on a compute, each refusal's reason, and the record of a refused `RUN`.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request as HttpRequest, StatusCode, header};
use krishiv_platform_api::FrameConfig;
use krishiv_platform_api::internal::{COMPUTE_INTERNAL_AUDIENCE, Program, VerifyToken};
use krishiv_platform_identity::authority::{Authority, ROLE_STATEMENTS};
use krishiv_platform_store::install::init_identity;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ComputeId, OrgId, PersonId, PlatformId as _, WorkspaceId};
use platformd::compute_internal::router;
use platformd::install_authority::InstallAuthority;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const PATH: &str = "/internal/compute/v1/access:check";
const MCP: &str = "krishiv-dataplane/platform-mcp";
const CLIENT: &str = "client-1";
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
    for (principal, object, outcome, reason, _, _) in &records {
        assert_eq!(principal, &person);
        assert_eq!(object, &compute);
        assert_eq!(outcome, "denied");
        assert_eq!(reason.as_deref(), Some("permission_denied"));
    }
    let tokens: Vec<_> = records.iter().map(|r| (r.4.as_deref(), r.5)).collect();
    assert_eq!(
        tokens,
        [(None, false), (Some("j1"), false), (Some("j1"), true)]
    );
    let program = || asked("permission_denied", Some("j1"), Some(SHA256));
    assert_eq!(
        w.sessions().await?,
        [asked("permission_denied", None, None), program(), program()]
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
