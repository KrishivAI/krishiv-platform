// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The MCP statement route's store backends and its mount on `serve`'s program-internal socket, against a migrated
//! Postgres: the live `jti` check, the compute resolve, the fail-closed refusals with their classes and one
//! `mcp_statement.run` record per statement.

use std::error::Error;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::serve::bind_unix;
use krishiv_platform_catalog::names;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_mcp::StatementRequest;
use krishiv_platform_mcp::errors::READ_ONLY_UNAVAILABLE;
use krishiv_platform_mcp::errors::{NO_COMPUTE, TOKEN_NOT_LIVE};
use krishiv_platform_mcp::internal::{
    McpTokenRows as _, StatementAudit as _, StatementCaps, StatementComputes as _,
    StatementOutcome, StatementRecord,
};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::onboarding::{StepName, onboarding_state};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{
    ErrorCode, OrgId, PersonId, PlatformId, PrincipalKind, PrincipalRef, ServicePrincipalId,
    WorkspaceId,
};
use platformd::mcp_statements::{StoreAudit, StoreComputes, StoreTokens};
use platformd::serve::{ServeConfig, ServeError, start};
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

impl Fixture {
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
async fn the_compute_resolves_by_name_or_id_and_runs_nothing() -> TestResult {
    let f = fixture().await?;
    let computes = StoreComputes(f.db.store.clone());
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
    let principal = f.request(None).principal;
    let refused = computes.may_run(&principal, &compute).await;
    assert_eq!(
        refused.err().map(|e| e.code()),
        Some(ErrorCode::PermissionDenied)
    );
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

/// One `POST /internal/v1/mcp/statements` over the socket: the status and the body.
async fn post(socket: &std::path::Path, body: &str) -> Result<(u16, String), Box<dyn Error>> {
    let mut stream = UnixStream::connect(socket).await?;
    let request = format!(
        "POST /internal/v1/mcp/statements HTTP/1.1\r\nhost: platformd\r\ncontent-type: application/json\r\n\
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

#[tokio::test]
async fn serve_refuses_a_program_socket_it_cannot_bind() -> TestResult {
    let f = fixture().await?;
    let dir = socket_dir()?;
    let socket = dir.join("missing").join("programs.sock");
    let any: SocketAddr = "127.0.0.1:0".parse()?;
    let config = ServeConfig {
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
        programs_socket: Some(socket.clone()),
        compute_internal: None,
        authority_dir: None,
        computes: None,
        storage_root: None,
        samples_dir: None,
        admission: Admission::default(),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
    };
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
    let dir = socket_dir()?;
    let socket = dir.join("programs.sock");
    let any: SocketAddr = "127.0.0.1:0".parse()?;
    let config = ServeConfig {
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
        programs_socket: Some(socket.clone()),
        compute_internal: None,
        authority_dir: None,
        computes: None,
        storage_root: None,
        samples_dir: None,
        admission: Admission::default(),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
    };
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
    let (status, body) = post(&socket, &serde_json::to_string(&stale)?).await?;
    assert_eq!(status, 404, "{body}");
    assert!(body.contains(TOKEN_NOT_LIVE), "{body}");
    // No compute named and none set: the class, one refused record.
    let (status, body) = post(&socket, &serde_json::to_string(&f.request(None))?).await?;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains(NO_COMPUTE), "{body}");
    // A live token on a compute: no access decision yet, so refused, one refused record with the compute.
    let (status, body) = post(&socket, &serde_json::to_string(&f.request(Some("c1")))?).await?;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("permission_denied"), "{body}");

    let records = f.records().await?;
    assert_eq!(
        records,
        vec![
            ("denied".to_owned(), None, Some(NO_COMPUTE.to_owned()), None),
            (
                "denied".to_owned(),
                None,
                Some("permission_denied".to_owned()),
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
    for (code, count) in [
        ("not_found", 1),
        ("invalid_request", 1),
        ("permission_denied", 1),
    ] {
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
        answer.starts_with("HTTP/1.1 403"),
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
        client_id: client,
    };
    let token = signer.mcp_token(&subject, jti, SystemTime::now())?;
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
        client_id: McpClientId::from_uuid(Uuid::new_v4()),
        ..subject
    };
    let other = signer.mcp_token(&other, jti, SystemTime::now())?;
    let old = signer.mcp_token(&subject, jti, SystemTime::now() - Duration::from_secs(3600))?;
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
