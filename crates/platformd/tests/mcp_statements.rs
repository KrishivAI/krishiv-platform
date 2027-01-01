// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The MCP statement route's store backends and its mount on `serve`'s program-internal socket, against a migrated
//! Postgres: the live `jti` check, the compute resolve, the fail-closed refusals with their classes and one
//! `mcp_statement.run` record per statement.

use std::error::Error;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_api::serve::bind_unix;
use krishiv_platform_catalog::names;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::statement_api::{
    CancelAnswer, ENGINE_NOT_READ_ONLY, EngineFailure, NoAnswer, PageLimits, PageRead, Progress,
    ResultTypes, StatementEngine, Submission, Submitted, Target,
};
use krishiv_platform_engine_client::load::LoadPlan;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_mcp::StatementRequest;
use krishiv_platform_mcp::errors::READ_ONLY_UNAVAILABLE;
use krishiv_platform_mcp::errors::{NO_COMPUTE, TOKEN_NOT_LIVE};
use krishiv_platform_mcp::internal::{
    McpTokenRows as _, StatementAudit as _, StatementCaps, StatementComputes as _,
    StatementOutcome, StatementRecord,
};
use krishiv_platform_mcp::proposals::{McpProposals as _, ProposeRequest};
use krishiv_platform_mcp::reads::READS;
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::onboarding::{StepName, onboarding_state};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{
    ComputeId, ErrorCode, OrgId, PersonId, PlatformId, PrincipalKind, PrincipalRef,
    ServicePrincipalId, SupportId, WorkspaceId,
};
use platformd::mcp_proposals::StoreProposals;
use platformd::mcp_statements::{StoreAudit, StoreComputes, StoreTokens};
use platformd::serve::{ServeConfig, ServeError, start};
use platformd::settings_file::{JobSettings, MailSettings};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixStream;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A change to a request.
type Change = fn(&mut StatementRequest);

/// One `mcp_statement.run` record: outcome, `details.state`, reason class, compute id.
type RecordRow = (String, Option<String>, Option<String>, Option<String>);

/// One organization, workspace, person, compute `c1` and a live token `j1` of client `cl1`.
struct Fixture {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    person: Uuid,
    compute: Uuid,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws, person, compute) = (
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
    .bind(person)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'l1')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'l1', 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by, idle_timeout) \
         VALUES ($1, $2, $3, 'C1', 'c1', 'caaaaaaaaaaaaaaaaaaaaaaaab', 'shared', 'small', 'sql', 'local', '4.1', $4, $4, 1800)",
    )
    .bind(org)
    .bind(ws)
    .bind(compute)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    // `j1` live for five minutes, `j-old` expired a second ago.
    for (jti, seconds) in [("j1", 300_i32), ("j-old", -1)] {
        sqlx::query(
            "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at) \
             VALUES ($1, $2, $3, $4, 'cl1', now() + make_interval(secs => $5))",
        )
        .bind(org)
        .bind(ws)
        .bind(jti)
        .bind(person)
        .bind(seconds)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Fixture {
        db,
        org,
        ws,
        person,
        compute,
    })
}

/// An engine too old to open a read-only session: it refuses each statement before it runs.
struct OldEngine;

impl StatementEngine for OldEngine {
    fn takes_writes<'a>(
        &'a self,
        _: &'a krishiv_platform_computes::statement_api::Target,
    ) -> BoxFuture<'a, Result<bool, NoAnswer>> {
        Box::pin(async { Ok(false) })
    }

    fn submit<'a>(&'a self, _s: &'a Submission) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async {
            Ok(Submitted::Refused(EngineFailure {
                class: ENGINE_NOT_READ_ONLY.to_owned(),
                sqlstate: None,
                start: None,
                stop: None,
                message: "no read-only session".to_owned(),
            }))
        })
    }

    fn submit_load<'a>(
        &'a self,
        _: &'a Target,
        _: LoadPlan,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("no load is sent here".into())) })
    }

    fn progress<'a>(
        &'a self,
        _target: &'a Target,
        _wait: Duration,
    ) -> BoxFuture<'a, Result<Progress, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("nothing runs here".into())) })
    }

    fn page<'a>(
        &'a self,
        _target: &'a Target,
        _cursor: Option<&'a str>,
        _types: Option<&'a ResultTypes>,
        _limits: PageLimits,
    ) -> BoxFuture<'a, Result<PageRead, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("nothing runs here".into())) })
    }

    fn release<'a>(&'a self, _target: &'a Target) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn cancel<'a>(&'a self, _target: &'a Target) -> BoxFuture<'a, Result<CancelAnswer, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("nothing runs here".into())) })
    }
}

impl Fixture {
    fn computes(&self) -> StoreComputes {
        StoreComputes::new(self.db.store.clone(), Arc::new(OldEngine))
    }

    /// Runs `sql` in the workspace's scope with `binds`.
    async fn exec(&self, sql: &'static str, binds: &[Uuid]) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let mut query = sqlx::query(sql);
        for id in binds {
            query = query.bind(*id);
        }
        query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Another person of the organization, in no workspace.
    async fn other(&self) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $2::text, $2::text, $2::text || '@x', $2::text || '@x')",
        )
        .bind(self.org)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// An agent the fixture's person owns, in no workspace.
    async fn agent(&self) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        for sql in [
            "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'agent', $2::text, $3::text)",
            "INSERT INTO agents (org_id, id, name_key, owner_id, purpose, created_by) \
             VALUES ($1, $2, $2::text, $3, 'Answers questions.', $3)",
        ] {
            sqlx::query(sql)
                .bind(self.org)
                .bind(id)
                .bind(self.person)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(id)
    }

    /// `agent` as a `viewer` of the workspace, as admitting it leaves it.
    async fn admit(&self, agent: Uuid) -> TestResult {
        self.exec(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'viewer', $4)",
            &[self.org, self.ws, agent, self.person],
        )
        .await
    }

    /// [`Self::request`] of `agent` instead of the person.
    fn agent_request(&self, agent: Uuid, compute: Option<&str>) -> StatementRequest {
        StatementRequest {
            principal: PrincipalRef {
                kind: PrincipalKind::Agent,
                id: ServicePrincipalId::from_uuid(agent).to_string(),
                name: None,
            },
            ..self.request(compute)
        }
    }

    /// An agent named `helper`, admitted to the workspace.
    async fn helper(&self) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key) \
             VALUES ($1, $2, 'agent', 'helper', 'helper')",
        )
        .bind(self.org)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.exec(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'viewer', $4)",
            &[self.org, self.ws, id, self.person],
        )
        .await?;
        Ok(id)
    }

    /// How many refused filings are on record.
    async fn refused_filings(&self) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let count = sqlx::query_scalar(
            "SELECT count(*) FROM audit_records WHERE action = 'mcp_proposal.file' AND outcome = 'denied'",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(count)
    }

    /// The fixture's person as a `viewer` of the workspace.
    async fn viewer(&self) -> TestResult {
        self.exec(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
            &[self.org, self.ws, self.person],
        )
        .await?;
        self.exec(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'viewer', $3)",
            &[self.org, self.ws, self.person],
        )
        .await
    }

    /// `c1` as the workspace's default compute for MCP.
    async fn default_is_c1(&self) -> TestResult {
        self.exec(
            "INSERT INTO workspace_agent_settings (org_id, workspace_id, default_mcp_compute_id) VALUES ($1, $2, $3)",
            &[self.org, self.ws, self.compute],
        )
        .await
    }

    /// Gives `c1` to somebody else: the fixture's person loses the standing of its owner.
    async fn give_c1_away(&self) -> TestResult {
        let other = self.other().await?;
        self.exec(
            "UPDATE computes SET owner_principal = $3 WHERE org_id = $1 AND workspace_id = $2 AND id = $4",
            &[self.org, self.ws, other, self.compute],
        )
        .await
    }

    /// Another compute of the workspace, named `name`.
    async fn compute_named(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by, idle_timeout) \
             VALUES ($1, $2, $3, $4, $6, \
                     translate(substr(replace($3::text, '-', ''), 1, 26), '0189', 'abcd'), \
                     'shared', 'small', 'sql', 'local', '4.1', $5, $5, 1800)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(name)
        .bind(self.person)
        // The resolver's own key, so the fixture cannot drift from it.
        .bind(names::name_key(name))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A statement of the person with token `j1` of `cl1` on compute `compute`.
    fn request(&self, compute: Option<&str>) -> StatementRequest {
        StatementRequest {
            org_id: OrgId::from_uuid(self.org).to_string(),
            workspace_id: WorkspaceId::from_uuid(self.ws).to_string(),
            principal: PrincipalRef {
                kind: PrincipalKind::Person,
                id: PersonId::from_uuid(self.person).to_string(),
                name: None,
            },
            client_id: "cl1".to_owned(),
            jti: "j1".to_owned(),
            compute: compute.map(str::to_owned),
            sql: "SELECT 1".to_owned(),
            max_rows: None,
            max_bytes: None,
            max_seconds: None,
            allow_heavy: false,
            form: None,
        }
    }

    /// The `mcp_statement.run` records: outcome, `details.state`, reason class, compute id.
    async fn records(&self) -> Result<Vec<RecordRow>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT outcome, details ->> 'state', reason_class, compute_id::text FROM audit_records \
             WHERE action = 'mcp_statement.run' ORDER BY at",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

#[tokio::test]
async fn a_token_is_live_only_as_its_row_names_it() -> TestResult {
    let f = fixture().await?;
    let tokens = StoreTokens(f.db.store.clone());
    assert!(tokens.live(&f.request(None)).await?, "the live row");
    let mut bare = f.request(None);
    bare.org_id = f.org.to_string();
    bare.workspace_id = f.ws.to_string();
    assert!(tokens.live(&bare).await?, "bare UUIDs name the same row");

    let changes: [(&str, Change); 9] = [
        ("expired", |r| r.jti = "j-old".to_owned()),
        ("unknown jti", |r| r.jti = "j2".to_owned()),
        ("other client", |r| r.client_id = "cl2".to_owned()),
        ("other principal", |r| {
            r.principal.id = PersonId::from_uuid(Uuid::new_v4()).to_string();
        }),
        ("a team", |r| r.principal.kind = PrincipalKind::Team),
        // The principal is compared as its canonical id only: a bare UUID would be recorded in a second form.
        ("bare principal id", |r| {
            r.principal.id = r
                .principal
                .id
                .parse::<PersonId>()
                .map(|id| id.as_uuid().to_string())
                .unwrap_or_default();
        }),
        // The person's UUID named as a service principal: the kind is compared too.
        ("wrong kind", |r| {
            r.principal.kind = PrincipalKind::ServicePrincipal;
            r.principal.id = r
                .principal
                .id
                .parse::<PersonId>()
                .map(|id| ServicePrincipalId::from_uuid(id.as_uuid()).to_string())
                .unwrap_or_default();
        }),
        ("malformed workspace", |r| {
            r.workspace_id = "ws_x".to_owned()
        }),
        ("other workspace", |r| {
            r.workspace_id = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
        }),
    ];
    for (what, change) in changes {
        let mut request = f.request(None);
        change(&mut request);
        assert!(!tokens.live(&request).await?, "{what}");
    }

    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND id = $2")
        .bind(f.org)
        .bind(f.person)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert!(
        !tokens.live(&f.request(None)).await?,
        "a deactivated person"
    );
    Ok(())
}

#[tokio::test]
async fn the_compute_resolves_by_name_or_id_and_an_old_engine_runs_nothing() -> TestResult {
    let f = fixture().await?;
    f.viewer().await?;
    let computes = f.computes();
    let none = computes.resolve(&f.request(None)).await;
    assert_eq!(
        none.err()
            .and_then(|e| e.class().map(str::to_owned))
            .as_deref(),
        Some(NO_COMPUTE)
    );
    let id = f.compute.to_string();
    for named in ["C1", "c1", id.as_str()] {
        let found = computes.resolve(&f.request(Some(named))).await?;
        assert_eq!(found.id, id, "{named}");
    }
    // A name that reads as a UUID (hyphenated, or 32 hex digits) is still a name when no compute has it as its id.
    for name in [
        Uuid::new_v4().to_string(),
        "deadbeefdeadbeefdeadbeefdeadbeef".to_owned(),
    ] {
        let named_id = f.compute_named(&name).await?;
        let found = computes.resolve(&f.request(Some(&name))).await?;
        assert_eq!(found.id, named_id.to_string(), "{name}");
    }
    for unknown in ["c2", &Uuid::new_v4().to_string()] {
        let missing = computes.resolve(&f.request(Some(unknown))).await;
        assert_eq!(
            missing.err().map(|e| e.code()),
            Some(ErrorCode::NotFound),
            "{unknown}"
        );
    }

    let compute = computes.resolve(&f.request(Some("c1"))).await?;
    computes.may_run(&f.request(Some("c1")), &compute).await?;
    f.exec(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
        &[f.org, f.ws, f.compute],
    )
    .await?;
    f.exec(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
                                      accepts_new, address) \
         VALUES ($1, $2, $4, $3, 'small', 'running', 'start', true, '127.0.0.1:15003')",
        &[f.org, f.ws, f.compute, Uuid::now_v7()],
    )
    .await?;
    let caps = StatementCaps::of(&f.request(None))?;
    let ran = computes
        .run(&f.request(Some("c1")), &compute, caps)
        .await
        .err()
        .ok_or("run gave rows")?;
    assert_eq!(ran.class(), Some(READ_ONLY_UNAVAILABLE));
    assert_eq!(ran.code(), ErrorCode::Unavailable);
    assert!(
        ran.message().contains(&id),
        "names the compute: {}",
        ran.message()
    );
    Ok(())
}

/// With no compute in the address the workspace's default is used, under the same decision; its name is not told to
/// a person who may not see it.
#[tokio::test]
async fn the_workspace_default_is_used_and_hidden_without_access() -> TestResult {
    let f = fixture().await?;
    f.default_is_c1().await?;
    f.give_c1_away().await?;
    let computes = f.computes();
    let request = f.request(None);
    let compute = computes.resolve(&request).await?;
    assert_eq!(compute.id, f.compute.to_string());

    let hidden = computes
        .may_run(&request, &compute)
        .await
        .err()
        .ok_or("a stranger may run")?;
    assert_eq!(hidden.code(), ErrorCode::NotFound);
    assert!(hidden.message().contains("default MCP compute"));
    assert!(
        !hidden.message().contains("C1") && !hidden.message().contains(&compute.id),
        "{}",
        hidden.message()
    );
    // Named in the address: the plain answer, as for a compute that is not there.
    let named = computes
        .may_run(&f.request(Some("c1")), &compute)
        .await
        .err()
        .ok_or("a stranger may run")?;
    assert_eq!(named.code(), ErrorCode::NotFound);
    assert!(!named.message().contains("default"), "{}", named.message());

    f.viewer().await?;
    computes.may_run(&request, &compute).await?;

    // A deleted default is no default.
    f.exec(
        "UPDATE computes SET deleted_at = now(), desired_state = 'stopped', start_refusal = 'deleted'
          WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        &[f.org, f.ws, f.compute],
    )
    .await?;
    let gone = computes.resolve(&request).await.err().ok_or("resolved")?;
    assert_eq!(gone.class(), Some(NO_COMPUTE));
    Ok(())
}

/// A refusal of `RUN` carries the decision's chain and writes no record of its own: the statement's one record,
/// which the route writes, holds the chain.
#[tokio::test]
async fn a_missing_run_is_one_record_with_its_chain() -> TestResult {
    let f = fixture().await?;
    f.give_c1_away().await?;
    // An organization admin sees the compute, but runs on it only with a role in the workspace or a grant.
    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
    )
    .bind(f.org)
    .bind(f.person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let computes = f.computes();
    let request = f.request(Some("c1"));
    let compute = computes.resolve(&request).await?;
    let denied = computes
        .may_run(&request, &compute)
        .await
        .err()
        .ok_or("it may run")?;
    assert_eq!(denied.code(), ErrorCode::PermissionDenied);
    let count = "SELECT count(*) FROM audit_records WHERE outcome = 'denied'";
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let before: i64 = sqlx::query_scalar(count).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    assert_eq!(before, 0, "the decision writes no record");

    let chain = denied
        .into_envelope(SupportId::from_bytes([1; 16])?)
        .error
        .chain
        .ok_or("a refusal of RUN has a chain")?;
    StoreAudit::new(f.db.store.clone(), Arc::new(SystemClock))
        .record(StatementRecord {
            org_id: request.org_id.clone(),
            workspace_id: request.workspace_id.clone(),
            principal: request.principal.clone(),
            client_id: request.client_id.clone(),
            jti: request.jti.clone(),
            compute_id: Some(compute.id.clone()),
            query_id: None,
            outcome: StatementOutcome::Refused,
            reason_class: Some("permission_denied".to_owned()),
            chain: Some(chain.clone()),
        })
        .await?;
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let stored: Vec<(String, Option<serde_json::Value>)> =
        sqlx::query_as("SELECT action, chain FROM audit_records WHERE outcome = 'denied'")
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    assert_eq!(stored, [("mcp_statement.run".to_owned(), Some(chain))]);
    Ok(())
}

/// Until service principals get their own rules, only a person or an agent runs, and nobody else learns a compute.
#[tokio::test]
async fn a_service_principal_runs_nothing() -> TestResult {
    let f = fixture().await?;
    let mut request = f.request(Some("c1"));
    request.principal = PrincipalRef {
        kind: PrincipalKind::ServicePrincipal,
        id: ServicePrincipalId::from_uuid(f.person).to_string(),
        name: None,
    };
    let refused = f
        .computes()
        .resolve(&request)
        .await
        .err()
        .ok_or("it resolved")?;
    assert_eq!(refused.code(), ErrorCode::PermissionDenied);
    assert!(
        refused.message().contains("a person or an agent only"),
        "{refused:?}"
    );
    Ok(())
}

/// An agent's own default compute comes before the workspace's, and its role lets it run there.
#[tokio::test]
async fn an_agent_runs_on_its_own_default_compute() -> TestResult {
    let f = fixture().await?;
    let agent = f.agent().await?;
    let computes = f.computes();
    let request = f.agent_request(agent, None);
    let c1 = f.compute.to_string();
    f.default_is_c1().await?;

    // Not admitted: it may not run there, and the refusal does not name the compute.
    let chosen = computes.resolve(&request).await?;
    let refused = computes
        .may_run(&request, &chosen)
        .await
        .err()
        .ok_or("an agent outside the workspace may run")?;
    assert_eq!(refused.code(), ErrorCode::NotFound);
    assert!(!refused.message().contains(&c1), "{refused:?}");

    f.admit(agent).await?;
    let chosen = computes.resolve(&request).await?;
    assert_eq!(chosen.id, c1, "the workspace's default");
    computes.may_run(&request, &chosen).await?;

    let own = f.compute_named("c2").await?;
    let c2 = own.to_string();
    f.exec(
        "INSERT INTO agent_workspace_limits (org_id, workspace_id, agent_id, default_compute_id, set_by) \
         VALUES ($1, $2, $3, $4, $5)",
        &[f.org, f.ws, agent, own, f.person],
    )
    .await?;
    let chosen = computes.resolve(&request).await?;
    assert_eq!(chosen.id, c2, "the agent's own default");
    computes.may_run(&request, &chosen).await?;
    // The person's default stays the workspace's.
    let chosen = computes.resolve(&f.request(None)).await?;
    assert_eq!(chosen.id, c1);
    Ok(())
}

#[tokio::test]
async fn each_outcome_is_one_record_and_only_success_is_finished() -> TestResult {
    let f = fixture().await?;
    let audit = StoreAudit::new(f.db.store.clone(), Arc::new(SystemClock));
    let request = f.request(None);
    for (outcome, reason) in [
        (StatementOutcome::Succeeded, None),
        (StatementOutcome::Cancelled, None),
        (StatementOutcome::Refused, Some("permission_denied")),
        (
            StatementOutcome::Failed,
            Some("KRISHIV_MCP_READ_ONLY_UNAVAILABLE"),
        ),
    ] {
        audit
            .record(StatementRecord {
                org_id: request.org_id.clone(),
                workspace_id: request.workspace_id.clone(),
                principal: request.principal.clone(),
                client_id: request.client_id.clone(),
                jti: request.jti.clone(),
                compute_id: Some(f.compute.to_string()),
                query_id: None,
                outcome,
                reason_class: reason.map(str::to_owned),
                chain: None,
            })
            .await?;
    }
    // The finished record is the person's first query, as Home reads it (`usr_…`).
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let state = onboarding_state(&mut tx, &PersonId::from_uuid(f.person).to_string()).await?;
    tx.commit().await?;
    let first = state
        .steps
        .iter()
        .find(|s| s.step == StepName::FirstQuery)
        .ok_or("no first_query step")?;
    assert!(first.done(), "first_query is done");

    let compute = Some(f.compute.to_string());
    assert_eq!(
        f.records().await?,
        vec![
            (
                "allowed".to_owned(),
                Some("finished".to_owned()),
                None,
                compute.clone()
            ),
            (
                "allowed".to_owned(),
                Some("cancelled".to_owned()),
                None,
                compute.clone()
            ),
            (
                "denied".to_owned(),
                None,
                Some("permission_denied".to_owned()),
                compute.clone()
            ),
            (
                "failed".to_owned(),
                None,
                Some("KRISHIV_MCP_READ_ONLY_UNAVAILABLE".to_owned()),
                compute,
            ),
        ]
    );

    // Only the first finished statement turned the setup step: a second one appends no event.
    audit
        .record(StatementRecord {
            org_id: request.org_id.clone(),
            workspace_id: request.workspace_id.clone(),
            principal: request.principal.clone(),
            client_id: request.client_id.clone(),
            jti: request.jti.clone(),
            compute_id: Some(f.compute.to_string()),
            query_id: None,
            outcome: StatementOutcome::Succeeded,
            reason_class: None,
            chain: None,
        })
        .await?;
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox WHERE type = 'onboarding.changed' AND subject_id = $1",
    )
    .bind(f.person)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(events, 1);
    Ok(())
}

/// MCP-DENY-COUNT: an agent looping on a refused statement gets the same refusal every time, but past the
/// identical key's cap of 10 a minute it is only counted. A refusal before any compute resolved is keyed on the
/// workspace, whichever spelling of the workspace id the request used.
#[tokio::test]
async fn looped_refused_statements_write_ten_records_a_minute() -> TestResult {
    let f = fixture().await?;
    // Refusals are counted in the audit's clock's minute: pinned, so a slow run never splits the twelve over two.
    let audit = StoreAudit::new(
        f.db.store.clone(),
        Arc::new(ManualClock::at(Timestamp::now())),
    );
    let request = f.request(None);
    let refused = |compute_id: Option<String>, workspace_id: String| StatementRecord {
        org_id: request.org_id.clone(),
        workspace_id,
        principal: request.principal.clone(),
        client_id: request.client_id.clone(),
        jti: request.jti.clone(),
        compute_id,
        query_id: None,
        outcome: StatementOutcome::Refused,
        reason_class: Some("permission_denied".to_owned()),
        chain: None,
    };
    for i in 0..12 {
        audit
            .record(refused(
                Some(f.compute.to_string()),
                request.workspace_id.clone(),
            ))
            .await?;
        // No compute: the prefixed and the bare workspace id are one key.
        let workspace = if i % 2 == 0 {
            request.workspace_id.clone()
        } else {
            f.ws.to_string()
        };
        audit.record(refused(None, workspace)).await?;
    }
    let records = f.records().await?;
    let on = |compute: Option<String>| records.iter().filter(|r| r.3 == compute).count();
    assert_eq!((on(Some(f.compute.to_string())), on(None)), (10, 10));
    assert!(records.iter().all(|r| r.0 == "denied"), "{records:?}");
    let mut admin = f.db.connect_admin().await?;
    let counters: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT key_level, count, rows_written FROM audit_denial_counts \
         UNION ALL SELECT key_level, count, rows_written FROM org_audit_denial_counts ORDER BY 1, 2",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(
        counters,
        vec![
            ("identical".to_owned(), 12, 10),
            ("identical".to_owned(), 12, 10),
            ("principal".to_owned(), 20, 20),
        ]
    );
    Ok(())
}

/// A refusal that names no reason is recorded with the reason its count key uses, `permission_denied`.
#[tokio::test]
async fn a_refusal_with_no_reason_records_permission_denied() -> TestResult {
    let f = fixture().await?;
    let request = f.request(None);
    StoreAudit::new(f.db.store.clone(), Arc::new(SystemClock))
        .record(StatementRecord {
            org_id: request.org_id.clone(),
            workspace_id: request.workspace_id.clone(),
            principal: request.principal.clone(),
            client_id: request.client_id.clone(),
            jti: request.jti.clone(),
            compute_id: None,
            query_id: None,
            outcome: StatementOutcome::Refused,
            reason_class: None,
            chain: None,
        })
        .await?;
    assert_eq!(
        f.records().await?,
        vec![(
            "denied".to_owned(),
            None,
            Some("permission_denied".to_owned()),
            None
        )]
    );
    Ok(())
}

/// A fresh `0700` directory for the socket.
fn socket_dir() -> Result<PathBuf, Box<dyn Error>> {
    let dir = std::env::temp_dir().join(format!("krishiv-programs-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

const STATEMENTS: &str = "/internal/v1/mcp/statements";

#[tokio::test]
async fn an_activity_row_is_written_only_under_its_own_organization() -> TestResult {
    let f = fixture().await?;
    let dir = socket_dir()?;
    let socket = dir.join("programs.sock");
    let started = start(&programs_config(&f, &socket)?).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(started.run(async move {
        let _ = stopped.await;
    }));
    let agent = Uuid::new_v4();
    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'agent', 'g', 'g')",
    )
    .bind(f.org)
    .bind(agent)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let request = |workspace: Uuid, kind: &str, id: String| {
        json!({
            "org_id": f.org.to_string(),
            "workspace_id": workspace.to_string(),
            "rows": [{
                "call_id": Uuid::new_v4().simple().to_string(),
                "event_time": Timestamp::now(),
                "principal": {"kind": kind, "id": id},
                "surface": "platform_mcp",
                "tool": "server_status",
                "tool_class": "read",
                "vocabulary_version": "1",
                "inputs_redacted": "{}",
                "outcome": "ok",
                "latency_ms": 1,
                "support_id": "s",
            }],
        })
        .to_string()
    };
    let person = |id: Uuid| PersonId::from_uuid(id).to_string();
    let own = person(f.person);
    let agent = ServicePrincipalId::from_uuid(agent).to_string();
    for (what, body, expected) in [
        ("its own", request(f.ws, "person", own.clone()), 200),
        ("an agent of its own", request(f.ws, "agent", agent), 200),
        (
            "a stranger's principal",
            request(f.ws, "person", person(Uuid::new_v4())),
            422,
        ),
        (
            "another workspace",
            request(Uuid::new_v4(), "person", own),
            422,
        ),
    ] {
        let (status, answer) = post(&socket, "/internal/v1/mcp/activity", &body).await?;
        assert_eq!(status, expected, "{what}: {answer}");
    }
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_activity")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(kept, 2);
    let _ = stop.send(());
    task.await??;
    Ok(())
}

/// One `POST /internal/v1/mcp/statements` over the socket: the status and the body.
async fn post(socket: &Path, route: &str, body: &str) -> Result<(u16, String), Box<dyn Error>> {
    let mut stream = UnixStream::connect(socket).await?;
    let request = format!(
        "POST {route} HTTP/1.1\r\nhost: platformd\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await?;
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_string(&mut answer)).await??;
    let status = answer.split(' ').nth(1).ok_or("no status line")?.parse()?;
    let body = answer
        .split("\r\n\r\n")
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    Ok((status, body))
}

/// The ops listener's `GET /metrics` text.
async fn get_metrics(ops: SocketAddr) -> Result<String, Box<dyn Error>> {
    let mut stream = tokio::net::TcpStream::connect(ops).await?;
    stream
        .write_all(b"GET /metrics HTTP/1.1\r\nhost: platformd\r\nconnection: close\r\n\r\n")
        .await?;
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_string(&mut answer)).await??;
    Ok(answer)
}

/// `serve` with every port free and its program routes on `socket`.
fn programs_config(f: &Fixture, socket: &Path) -> Result<ServeConfig, Box<dyn Error>> {
    let any: SocketAddr = "127.0.0.1:0".parse()?;
    Ok(ServeConfig {
        app: f.db.options(Role::App),
        cross_org: f.db.options(Role::CrossOrg),
        position: f.db.options(Role::Position),
        housekeeping: f.db.options(Role::Housekeeping),
        public: any,
        ops: any,
        object_store: None,
        console_dir: None,
        console_url: "https://console.krishiv.test".to_owned(),
        forwarded: None,
        programs_socket: Some(socket.to_owned()),
        compute_internal: None,
        programs_tls: None,
        router: None,
        external_uid: None,
        sandboxes: None,
        authority_dir: None,
        root_key: None,
        computes: None,
        storage_root: None,
        samples_dir: None,
        mcp_spool_dir: None,
        admission: Admission::default(),
        backup: platformd::backup::targets::BackupSettings::default(),
        limits: RequestLimits::default(),
        jobs: JobSettings::default(),
        mail: MailSettings::default(),
        compute: Default::default(),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
    })
}

#[tokio::test]
async fn serve_refuses_a_program_socket_it_cannot_bind() -> TestResult {
    let f = fixture().await?;
    let dir = socket_dir()?;
    let socket = dir.join("missing").join("programs.sock");
    let config = programs_config(&f, &socket)?;
    let refused = start(&config).await;
    assert!(
        matches!(&refused, Err(ServeError::BindSocket { path, .. }) if *path == socket),
        "{:?}",
        refused.as_ref().err()
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn serve_mounts_the_statement_route_on_the_program_socket() -> TestResult {
    let f = fixture().await?;
    // No access to `c1`: the route is refused by the decision, and no engine is asked.
    f.give_c1_away().await?;
    let dir = socket_dir()?;
    let socket = dir.join("programs.sock");
    let config = programs_config(&f, &socket)?;
    let started = start(&config).await?;
    assert!(started.serves_programs());
    let ops = started.ops_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(started.run(async move {
        let _ = stopped.await;
    }));
    let mode = std::fs::metadata(&socket)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o660, "the socket's mode");

    // A token that is not live: refused before any compute is looked at, and no record.
    let mut stale = f.request(Some("c1"));
    stale.jti = "j-old".to_owned();
    let (status, body) = post(&socket, STATEMENTS, &serde_json::to_string(&stale)?).await?;
    assert_eq!(status, 404, "{body}");
    assert!(body.contains(TOKEN_NOT_LIVE), "{body}");
    // No compute named and none set: the class, one refused record.
    let (status, body) = post(
        &socket,
        STATEMENTS,
        &serde_json::to_string(&f.request(None))?,
    )
    .await?;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains(NO_COMPUTE), "{body}");
    // A live token on a compute: the person has no access to it, so it is not found, one refused record
    // with the compute.
    let (status, body) = post(
        &socket,
        STATEMENTS,
        &serde_json::to_string(&f.request(Some("c1")))?,
    )
    .await?;
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("not_found"), "{body}");

    let records = f.records().await?;
    assert_eq!(
        records,
        vec![
            ("denied".to_owned(), None, Some(NO_COMPUTE.to_owned()), None),
            (
                "denied".to_owned(),
                None,
                Some("not_found".to_owned()),
                Some(f.compute.to_string())
            ),
        ]
    );

    // The socket's answers are counted in the one registry the ops listener's `/metrics` serves.
    let metrics = get_metrics(ops).await?;
    // Beside them, the queue of starts as the database has it.
    for line in [
        "\nkrishiv_platform_admission_start_slots 4\n",
        "\nkrishiv_platform_admission_starts_queued 0\n",
    ] {
        assert!(metrics.contains(line), "{line} in {metrics}");
    }
    for (code, count) in [("not_found", 2), ("invalid_request", 1)] {
        let series = format!(
            "krishiv_platform_http_requests_total{{route=\"/internal/v1/mcp/statements\",method=\"POST\",code=\"{code}\"}} {count}\n"
        );
        assert!(metrics.contains(&series), "{series} in {metrics}");
    }

    // A request whose body is half sent holds the drain open.
    let body = serde_json::to_string(&f.request(Some("c1")))?;
    let (head, tail) = body.split_at(body.len() / 2);
    let mut held = UnixStream::connect(&socket).await?;
    held.write_all(
        format!(
            "POST /internal/v1/mcp/statements HTTP/1.1\r\nhost: platformd\r\ncontent-type: application/json\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n{head}",
            body.len()
        )
        .as_bytes(),
    )
    .await?;
    held.flush().await?;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let _ = stop.send(());
    // The file goes when the stop fires, while this process's listener is still open, not after the drain.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while socket.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the socket file is still there after the stop"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !task.is_finished(),
        "the held request ended the drain early"
    );
    // A second `platformd` binds the path during the drain; the first one's end must leave its socket alone.
    let second = bind_unix(&socket, 0o660)?;
    held.write_all(tail.as_bytes()).await?;
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(30), held.read_to_string(&mut answer)).await??;
    assert!(
        answer.starts_with("HTTP/1.1 404"),
        "the held request is answered: {answer}"
    );
    tokio::time::timeout(Duration::from_secs(30), task).await???;
    assert!(
        socket.exists(),
        "the second listener's socket file was removed"
    );
    drop(second);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// The answer of one read tool for `request`'s token, over the program socket.
async fn read_tool(
    socket: &Path,
    request: &StatementRequest,
    read: Value,
) -> Result<(u16, Value), Box<dyn Error>> {
    let body = json!({
        "org_id": request.org_id,
        "workspace_id": request.workspace_id,
        "principal": request.principal,
        "client_id": request.client_id,
        "jti": request.jti,
        "read": read,
    });
    let (status, body) = post(socket, READS.path, &body.to_string()).await?;
    Ok((status, serde_json::from_str(&body)?))
}

/// The texts at `field` of the rows of `list`.
fn texts<'a>(answer: &'a Value, list: &str, field: &str) -> Vec<&'a str> {
    answer["result"][list]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row[field].as_str())
        .collect()
}

/// The read tools over `serve`'s own wiring: each call reads the person's rights again, so a role taken away shows in
/// the next answer while the token is still live.
#[tokio::test]
async fn the_read_tools_answer_only_what_the_person_may_see() -> TestResult {
    let f = fixture().await?;
    let stranger = f.other().await?;
    let mut admin = f.db.connect_admin().await?;
    for (query, person, state) in [
        ("mine", f.person, "finished"),
        ("mine-failed", f.person, "failed"),
        ("theirs", stranger, "finished"),
    ] {
        sqlx::query(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, compute_name, session_id, query_id, \
             ended_at, member_id, state, principal_id, principal_kind, statement_text, submitted_at, wall_ns, seq, \
             ended_by) \
             VALUES ($1, $2, $3, 'C1', 's1', $4, now(), 'm1', $5, $6, 'person', $4, now() - interval '1 second', \
             3000000, 1, 'engine')",
        )
        .bind(f.org)
        .bind(f.ws)
        .bind(ComputeId::from_uuid(f.compute).to_string())
        .bind(query)
        .bind(state)
        .bind(PersonId::from_uuid(person).to_string())
        .execute(&mut admin)
        .await?;
    }
    let dir = socket_dir()?;
    let socket = dir.join("programs.sock");
    let started = start(&programs_config(&f, &socket)?).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(started.run(async move {
        let _ = stopped.await;
    }));
    let live = f.request(None);
    let list = json!({"tool": "list_computes"});
    let get = json!({"tool": "get_compute", "compute": "c1"});

    let history = json!({"tool": "query_history"});

    // What the workspace wrote about its data: one term everybody may read, and one not finished yet.
    for (name, state) in [("Churn", "published"), ("Churn of mine", "draft")] {
        sqlx::query(
            "INSERT INTO context_items (org_id, workspace_id, id, kind, name, name_key, document, source, state, \
             created_by) \
             VALUES ($1, $2, gen_random_uuid(), 'term', $3, lower($3), \
             '{\"kind\": \"term\", \"definition\": \"Customers who left.\"}', 'the data team', $4, $5)",
        )
        .bind(f.org)
        .bind(f.ws)
        .bind(name)
        .bind(state)
        .bind(stranger)
        .execute(&mut admin)
        .await?;
    }
    let terms = json!({"tool": "search_terms", "query": "churn"});
    let verified = json!({"tool": "list_verified_queries"});
    let table = json!({"tool": "get_table_context", "table": "main.sales.orders"});

    // Not in the workspace: every tool answers as for a workspace that never was, the person's own statements too.
    for read in [&list, &get, &history, &terms, &verified, &table] {
        let (status, answer) = read_tool(&socket, &live, read.clone()).await?;
        assert_eq!(status, 404, "{answer}");
        assert!(!answer.to_string().contains("mine"), "{answer}");
    }

    // An agent in the workspace sees the compute as a person with its role does, and no person's statements.
    let agent = f.agent().await?;
    f.exec(
        "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at) \
         VALUES ($1, $2, 'j-agent', $3, 'cl1', now() + interval '5 minutes')",
        &[f.org, f.ws, agent],
    )
    .await?;
    let as_agent = StatementRequest {
        jti: "j-agent".to_owned(),
        ..f.agent_request(agent, None)
    };
    let (status, answer) = read_tool(&socket, &as_agent, list.clone()).await?;
    assert_eq!(status, 404, "{answer}");
    f.admit(agent).await?;
    let (status, answer) = read_tool(&socket, &as_agent, list.clone()).await?;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(texts(&answer, "computes", "name"), ["C1"], "{answer}");
    let (status, answer) = read_tool(&socket, &as_agent, history.clone()).await?;
    assert_eq!(status, 200, "{answer}");
    assert!(
        texts(&answer, "queries", "statement").is_empty(),
        "{answer}"
    );

    // A role with `USE` shows the compute, its limits, and the person's own history: they manage nothing.
    f.viewer().await?;
    let (status, answer) = read_tool(&socket, &live, list.clone()).await?;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(texts(&answer, "computes", "name"), ["C1"], "{answer}");
    let (status, answer) = read_tool(&socket, &live, get.clone()).await?;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["result"]["size"], "small", "{answer}");
    assert_eq!(answer["result"]["limits"]["calls_at_once"], 4, "{answer}");
    let absent = json!({"tool": "get_compute", "compute": "never"});
    let (status, answer) = read_tool(&socket, &live, absent).await?;
    assert_eq!(status, 404, "{answer}");
    let (status, answer) = read_tool(&socket, &live, history.clone()).await?;
    assert_eq!(status, 200, "{answer}");
    let mut seen = texts(&answer, "queries", "statement");
    seen.sort_unstable();
    assert_eq!(seen, ["mine", "mine-failed"], "{answer}");
    let failed = json!({"tool": "query_history", "status": "failed"});
    let (_, answer) = read_tool(&socket, &live, failed).await?;
    assert_eq!(
        texts(&answer, "queries", "statement"),
        ["mine-failed"],
        "{answer}"
    );
    assert_eq!(answer["result"]["queries"][0]["duration_ms"], 3, "{answer}");
    let unknown = json!({"tool": "query_history", "status": "lost"});
    let (status, answer) = read_tool(&socket, &live, unknown).await?;
    assert_eq!(status, 400, "{answer}");

    // The finished term, with what it needs to be named as a source, and not the draft. A table that is not there.
    let (status, answer) = read_tool(&socket, &live, terms.clone()).await?;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(texts(&answer, "terms", "name"), ["Churn"], "{answer}");
    let term = &answer["result"]["terms"][0];
    assert!(
        term["id"].as_str().is_some_and(|id| id.starts_with("ctx_")),
        "{answer}"
    );
    assert_eq!(term["version"], 1, "{answer}");
    assert_eq!(term["source"], "the data team", "{answer}");
    let (status, answer) = read_tool(&socket, &live, verified.clone()).await?;
    assert_eq!(status, 200, "{answer}");
    assert!(
        texts(&answer, "verified_queries", "name").is_empty(),
        "{answer}"
    );
    let (status, answer) = read_tool(&socket, &live, table.clone()).await?;
    assert_eq!(status, 404, "{answer}");

    // `c1` is somebody else's now: the person still may use it by role, and the history stays their own.
    f.give_c1_away().await?;
    let (_, answer) = read_tool(&socket, &live, history.clone()).await?;
    assert_eq!(texts(&answer, "queries", "statement").len(), 2, "{answer}");

    // The role is taken away while the token is live: a member with no role sees no compute, and keeps their own
    // history, as on the console's page (`use` on the workspace).
    f.exec(
        "DELETE FROM role_bindings WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3",
        &[f.org, f.ws, f.person],
    )
    .await?;
    let (status, answer) = read_tool(&socket, &live, list.clone()).await?;
    assert_eq!(status, 200, "{answer}");
    assert!(texts(&answer, "computes", "name").is_empty(), "{answer}");
    let (status, answer) = read_tool(&socket, &live, get.clone()).await?;
    assert_eq!(status, 404, "{answer}");
    let (_, answer) = read_tool(&socket, &live, history.clone()).await?;
    assert_eq!(texts(&answer, "queries", "statement").len(), 2, "{answer}");

    // Taken out of the workspace while the token is live: the next call shows nothing, the own statements included.
    f.exec(
        "DELETE FROM workspace_members WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3",
        &[f.org, f.ws, f.person],
    )
    .await?;
    for read in [&list, &get, &history, &terms, &verified, &table] {
        let (status, answer) = read_tool(&socket, &live, read.clone()).await?;
        assert_eq!(status, 404, "{answer}");
        assert!(!answer.to_string().contains("mine"), "{answer}");
    }

    // A token past its time, one named in another workspace, and one named as a service principal's.
    let mut stale = f.request(None);
    stale.jti = "j-old".to_owned();
    let mut elsewhere = f.request(None);
    elsewhere.workspace_id = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
    let mut service = f.request(None);
    service.principal.kind = PrincipalKind::ServicePrincipal;
    service.principal.id = ServicePrincipalId::from_uuid(f.person).to_string();
    for dead in [stale, elsewhere, service] {
        for read in [&list, &get, &history] {
            let (status, answer) = read_tool(&socket, &dead, read.clone()).await?;
            assert_eq!(status, 404, "{answer}");
            assert!(answer.to_string().contains(TOKEN_NOT_LIVE), "{answer}");
        }
    }

    let _ = stop.send(());
    tokio::time::timeout(Duration::from_secs(30), task).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// An agent's token names the agent, and a credential's id for its client.
#[tokio::test]
async fn an_agents_mcp_token_names_the_agent() -> TestResult {
    use std::time::SystemTime;

    use krishiv_platform_identity::signer::{McpSubject, Signer};
    use krishiv_platform_identity::verifier::PlatformKeys;
    use krishiv_platform_mcp::token::{TokenRefused, TokenVerifier as _};
    use krishiv_platform_types::AgentCredentialId;
    use platformd::mcp_tokens::McpTokens;

    let f = fixture().await?;
    let agent = f.agent().await?;
    f.admit(agent).await?;
    let dir = std::env::temp_dir().join(format!("krishiv-mcp-keys-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let made = Signer::load_or_create(&dir, SystemTime::now());
    std::fs::remove_dir_all(&dir)?;
    let (signer, _) = made?;
    let keys = PlatformKeys::new();
    keys.replace([(signer.kid().to_owned(), signer.public_key().to_vec())]);
    let tokens = McpTokens::new(keys, f.db.store.clone(), Arc::new(SystemClock));

    let credential = AgentCredentialId::from_uuid(Uuid::new_v4());
    let jti = Uuid::new_v4();
    let subject = McpSubject {
        org_id: f.org,
        workspace_id: WorkspaceId::from_uuid(f.ws),
        principal_id: agent,
        client_id: credential.into(),
    };
    let token = signer
        .mcp_token(&subject, jti, SystemTime::now(), None)?
        .token
        .expose()
        .to_owned();
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    sqlx::query(
        "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at) \
         VALUES ($1, $2, $3, $4, $5, now() + interval '15 minutes')",
    )
    .bind(f.org)
    .bind(f.ws)
    .bind(jti.to_string())
    .bind(agent)
    .bind(credential.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let good = tokens.verify(&token).await?;
    assert_eq!(good.principal.kind, PrincipalKind::Agent);
    assert_eq!(
        good.principal.id,
        ServicePrincipalId::from_uuid(agent).to_string()
    );
    assert_eq!(good.client_id, credential.to_string());

    f.exec(
        "DELETE FROM mcp_token_ids WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3",
        &[f.org, f.ws, agent],
    )
    .await?;
    assert_eq!(tokens.verify(&token).await, Err(TokenRefused::Invalid));
    Ok(())
}

/// An MCP token is good while its signature, its time and its live row are, and only as an MCP token.
#[tokio::test]
async fn an_mcp_token_is_good_while_its_row_lives() -> TestResult {
    use std::time::SystemTime;

    use krishiv_platform_identity::signer::{McpSubject, Signer};
    use krishiv_platform_identity::verifier::PlatformKeys;
    use krishiv_platform_mcp::token::{TokenRefused, TokenVerifier as _, is_mcp_audience};
    use krishiv_platform_types::McpClientId;
    use platformd::mcp_tokens::McpTokens;

    let f = fixture().await?;
    let dir = std::env::temp_dir().join(format!("krishiv-mcp-keys-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let made = Signer::load_or_create(&dir, SystemTime::now());
    std::fs::remove_dir_all(&dir)?;
    let (signer, _) = made?;
    let keys = PlatformKeys::new();
    keys.replace([(signer.kid().to_owned(), signer.public_key().to_vec())]);
    let tokens = McpTokens::new(keys, f.db.store.clone(), Arc::new(SystemClock));

    let (jti, client) = (Uuid::new_v4(), McpClientId::from_uuid(Uuid::new_v4()));
    let subject = McpSubject {
        org_id: f.org,
        workspace_id: WorkspaceId::from_uuid(f.ws),
        principal_id: f.person,
        client_id: client.into(),
    };
    let token = signer
        .mcp_token(&subject, jti, SystemTime::now(), None)?
        .token
        .expose()
        .to_owned();
    assert_eq!(
        tokens.verify(&token).await,
        Err(TokenRefused::Invalid),
        "no row"
    );

    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    sqlx::query(
        "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at) \
         VALUES ($1, $2, $3, $4, $5, now() + interval '15 minutes')",
    )
    .bind(f.org)
    .bind(f.ws)
    .bind(jti.to_string())
    .bind(f.person)
    .bind(client.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let good = tokens.verify(&token).await?;
    assert!(
        is_mcp_audience(&good.audience, &good.workspace_id),
        "{good:?}"
    );
    assert_eq!(good.workspace_name, "w");
    assert_eq!(good.principal.id, PersonId::from_uuid(f.person).to_string());
    assert_eq!(good.jti, jti.to_string());

    // The same key's other tokens, another client's claim on the row, and a token past its time.
    let member = signer.compute_internal_token(f.org, f.ws, Uuid::new_v4(), SystemTime::now())?;
    let other = McpSubject {
        client_id: McpClientId::from_uuid(Uuid::new_v4()).into(),
        ..subject
    };
    let other = signer
        .mcp_token(&other, jti, SystemTime::now(), None)?
        .token
        .expose()
        .to_owned();
    let old = signer
        .mcp_token(
            &subject,
            jti,
            SystemTime::now() - Duration::from_secs(3600),
            None,
        )?
        .token
        .expose()
        .to_owned();
    for (what, token) in [("member", &member), ("client", &other), ("old", &old)] {
        assert_eq!(
            tokens.verify(token).await,
            Err(TokenRefused::Invalid),
            "{what}"
        );
    }

    let mut admin = f.db.connect_admin().await?;
    // A store that cannot answer is no refusal of the token: the client tries it again.
    sqlx::query("ALTER TABLE mcp_token_ids RENAME TO mcp_token_ids_away")
        .execute(&mut admin)
        .await?;
    assert_eq!(tokens.verify(&token).await, Err(TokenRefused::Unavailable));
    sqlx::query("ALTER TABLE mcp_token_ids_away RENAME TO mcp_token_ids")
        .execute(&mut admin)
        .await?;
    tokens.verify(&token).await?;
    for (end, back) in [
        (
            "UPDATE principals SET state = 'deactivated' WHERE id = $1",
            "UPDATE principals SET state = 'active' WHERE id = $1",
        ),
        (
            "UPDATE workspaces SET deleted_at = now() WHERE id IN (SELECT workspace_id FROM mcp_token_ids WHERE principal_id = $1)",
            "UPDATE workspaces SET deleted_at = NULL WHERE id IN (SELECT workspace_id FROM mcp_token_ids WHERE principal_id = $1)",
        ),
        ("DELETE FROM mcp_token_ids WHERE principal_id = $1", ""),
    ] {
        sqlx::query(end).bind(f.person).execute(&mut admin).await?;
        assert_eq!(
            tokens.verify(&token).await,
            Err(TokenRefused::Invalid),
            "{end}"
        );
        if !back.is_empty() {
            sqlx::query(back).bind(f.person).execute(&mut admin).await?;
            tokens.verify(&token).await?;
        }
    }
    Ok(())
}

/// An agent's proposal is stored and read back, and the same one again answers the open one.
#[tokio::test]
async fn an_agent_files_a_proposal_once() -> TestResult {
    let f = fixture().await?;
    let agent = f.helper().await?;
    let filing = json!({
        "kind": "api",
        "summary": "Delete a stale term",
        "operation": "delete_context_item",
        "arguments": {"path": {"ws": WorkspaceId::from_uuid(f.ws).to_string(), "item": "i"}},
    });
    let request = ProposeRequest {
        org_id: OrgId::from_uuid(f.org).to_string(),
        workspace_id: WorkspaceId::from_uuid(f.ws).to_string(),
        principal: PrincipalRef {
            kind: PrincipalKind::Agent,
            id: ServicePrincipalId::from_uuid(agent).to_string(),
            name: Some("helper".to_owned()),
        },
        client_id: "cl1".to_owned(),
        jti: "j1".to_owned(),
        arguments: filing.as_object().cloned().ok_or("an object")?,
    };
    let proposals = StoreProposals::new(f.db.store.clone(), Arc::new(SystemClock));
    let first = proposals.propose(&request).await?;
    let again = proposals.propose(&request).await?;
    assert_eq!(first.result["state"], "open");
    assert_eq!(again.result["proposal"], first.result["proposal"]);
    let id = first.result["proposal"].as_str().ok_or("a proposal id")?;
    let page = format!("/w/{}/approvals/{id}", request.workspace_id);
    assert_eq!(first.result["url"], page.as_str());
    // A proposal past its time is not the open one, even before the housekeeping expires it.
    f.exec(
        "UPDATE proposals SET expires_at = now() - interval '1 second' WHERE workspace_id = $1",
        &[f.ws],
    )
    .await?;
    let anew = proposals.propose(&request).await?;
    assert_ne!(anew.result["proposal"], first.result["proposal"]);
    // A diff is free text: it is refused until the organization's storage takes it.
    let diff =
        json!({"kind": "diff", "summary": "s", "file": "a.sql", "base_version": "1", "diff": "-a"});
    let refused = proposals
        .propose(&ProposeRequest {
            arguments: diff.as_object().cloned().ok_or("an object")?,
            ..request
        })
        .await;
    assert_eq!(
        refused.err().map(|e| e.code()),
        Some(ErrorCode::InvalidRequest)
    );
    Ok(())
}

/// A person, a suspended agent and one removed from the workspace file nothing, and each refusal is on record.
#[tokio::test]
async fn a_refused_filing_is_on_record() -> TestResult {
    let f = fixture().await?;
    let agent = f.helper().await?;
    let filing = json!({
        "kind": "api",
        "summary": "Delete a stale term",
        "operation": "delete_context_item",
        "arguments": {"path": {"ws": WorkspaceId::from_uuid(f.ws).to_string(), "item": "i"}},
    });
    let by_agent = ProposeRequest {
        org_id: OrgId::from_uuid(f.org).to_string(),
        workspace_id: WorkspaceId::from_uuid(f.ws).to_string(),
        principal: PrincipalRef {
            kind: PrincipalKind::Agent,
            id: ServicePrincipalId::from_uuid(agent).to_string(),
            name: Some("helper".to_owned()),
        },
        client_id: "cl1".to_owned(),
        jti: "j1".to_owned(),
        arguments: filing.as_object().cloned().ok_or("an object")?,
    };
    let by_person = ProposeRequest {
        principal: PrincipalRef {
            kind: PrincipalKind::Person,
            id: PersonId::from_uuid(f.person).to_string(),
            name: None,
        },
        ..by_agent.clone()
    };
    let proposals = StoreProposals::new(f.db.store.clone(), Arc::new(SystemClock));
    let code = |filed: Result<_, krishiv_platform_types::ApiError>| filed.err().map(|e| e.code());
    let denied = Some(ErrorCode::PermissionDenied);
    assert_eq!(code(proposals.propose(&by_person).await), denied);
    assert_eq!(f.refused_filings().await?, 1);
    f.exec(
        "UPDATE principals SET state = 'deactivated' WHERE id = $1",
        &[agent],
    )
    .await?;
    assert_eq!(code(proposals.propose(&by_agent).await), denied);
    f.exec(
        "UPDATE principals SET state = 'active' WHERE id = $1",
        &[agent],
    )
    .await?;
    f.exec(
        "DELETE FROM role_bindings WHERE principal_id = $1",
        &[agent],
    )
    .await?;
    assert_eq!(code(proposals.propose(&by_agent).await), denied);
    assert!(f.refused_filings().await? >= 2);

    // No record, no answer of refusal: the client tries again.
    let mut admin = f.db.connect_admin().await?;
    sqlx::query("ALTER TABLE audit_records RENAME TO audit_records_away")
        .execute(&mut admin)
        .await?;
    assert_eq!(
        code(proposals.propose(&by_person).await),
        Some(ErrorCode::Unavailable)
    );
    Ok(())
}
