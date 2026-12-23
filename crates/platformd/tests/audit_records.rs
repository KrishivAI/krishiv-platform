// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The records that every served operation which changes something leaves, read from the tables of a served platform:
//! an allowed call leaves as many as the registry says ([`AuditRecords`]), a refused call one `denied` and a failed
//! call one `failed`. An operation a test has no request for is named in a list here, whose length is part of its
//! type, so a longer list is a visible change.
//!
//! Not here: the sign-in routes, which have no caller yet (the identity crate's tests), and the modules `platformd
//! serve` does not mount yet.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::{Audit, Credential, RouteEntry};
use krishiv_platform_catalog::Level;
use krishiv_platform_catalog::trash::STOP_OBJECTS;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::records::audit::{
    AuditRecord, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{
    AuditRecords, PersonId, PlatformId as _, ProposalId, ServicePrincipalId, SessionId, TeamId,
    TokenId, WebhookId, WorkspaceId, audit_action,
};
use platformd::managed::StorageRoot;
use platformd::serve::{ServeConfig, ServeError, public_entries, start};
use platformd::trash::trash;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

mod notebook_calls;

type TestResult = Result<(), Box<dyn Error>>;

const CONSOLE_URL: &str = "https://console.krishiv.test";

/// One record: its action, outcome, support id and the operation its details name.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
struct Record {
    id: Uuid,
    action: String,
    outcome: String,
    reason_class: Option<String>,
    support_id: Option<String>,
    operation: Option<String>,
}

/// Who calls.
#[derive(Clone, Copy)]
enum As<'a> {
    Session(&'a str),
    Token(&'a str),
}

/// The served operations that record and need a caller, by their id.
fn operations() -> BTreeMap<&'static str, &'static RouteEntry> {
    public_entries()
        .into_iter()
        .filter(|e| !matches!(e.audit, Audit::ReadNotRecorded))
        .filter(|e| !matches!(e.credential, Credential::Public))
        .filter_map(|e| Some((e.doc?.operation_id, e)))
        .collect()
}

struct World {
    db: TestDb,
    org: Uuid,
    person: Uuid,
    ws: Uuid,
    public: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), ServeError>>,
    /// The storage root.
    folder: PathBuf,
    seen: BTreeSet<Uuid>,
    calls: u32,
}

impl World {
    /// A served platform whose first person, the admin of the organization and of its workspace, redeemed the setup
    /// link.
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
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
        let ws = made
            .workspace_id
            .ok_or("setup makes the default workspace")?;
        made.tx.commit().await?;
        let any: SocketAddr = "127.0.0.1:0".parse()?;
        let folder = std::env::temp_dir().join(format!("platformd-audit-{}", Uuid::new_v4()));
        // Its own task: `start` is polled beside this test's future, not under it, so their stack frames do not add up.
        let config = ServeConfig {
            app: db.options(Role::App),
            cross_org: db.options(Role::CrossOrg),
            position: db.options(Role::Position),
            housekeeping: db.options(Role::Housekeeping),
            public: any,
            ops: any,
            object_store: None,
            console_dir: None,
            forwarded: None,
            console_url: CONSOLE_URL.to_owned(),
            programs_socket: None,
            compute_internal: None,
            authority_dir: None,
            computes: None,
            storage_root: Some(StorageRoot::parse(&format!("file://{}", folder.display()))?),
            samples_dir: None,
            egress: Egress::default(),
            oidc_secrets: EnvOrFile::env_only(),
            admission: Admission::default(),
        };
        let started = tokio::spawn(async move { start(&config).await }).await??;
        let public = started.public_addr()?;
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(started.run(async move {
            let _ = stopped.await;
        }));
        let mut world = Self {
            db,
            org,
            person,
            ws,
            public,
            stop,
            task,
            folder,
            seen: BTreeSet::new(),
            calls: 0,
        };
        world.new_records().await?;
        Ok(world)
    }

    async fn stop(self) -> TestResult {
        let _ = self.stop.send(());
        tokio::time::timeout(Duration::from_secs(30), self.task).await???;
        let folder = self.folder.clone();
        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(folder)).await??;
        Ok(())
    }

    /// The text of a new personal token.
    async fn token(&self, scope: TokenScope) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: self.person,
                name: &format!("made {}", Uuid::new_v4()),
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

    /// Ravi, who is of the organization and of none of its workspaces: his id and the text of a token of his.
    async fn ravi(&mut self) -> Result<(Uuid, String), Box<dyn Error>> {
        let ravi = Uuid::now_v7();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, 'person', 'Ravi', 'ravi', 'ravi@example.com', 'ravi@example.com', 'active')",
        )
        .bind(self.org)
        .bind(ravi)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let asha = std::mem::replace(&mut self.person, ravi);
        let his = self.token(TokenScope::Write).await;
        self.person = asha;
        Ok((ravi, his?))
    }

    /// The text of a read-only token of Mira, a second admin of the organization and of the workspace. A refused change
    /// is refused by the token's scope, whoever holds it; a second holder keeps each one's refusals of a minute under
    /// the cap of denied records a principal writes.
    async fn second_reader(&mut self) -> Result<String, Box<dyn Error>> {
        let mira = Uuid::now_v7();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, 'person', 'Mira', 'mira', 'mira@example.com', 'mira@example.com', 'active')",
        )
        .bind(self.org)
        .bind(mira)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $3)",
        )
        .bind(self.org)
        .bind(mira)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(mira)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'admin', $4)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(mira)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let asha = std::mem::replace(&mut self.person, mira);
        let hers = self.token(TokenScope::Read).await;
        self.person = asha;
        hers
    }

    /// The text of a new full session.
    async fn session(&self) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let origin = Origin {
            client: None,
            address: None,
        };
        let opened = session::open(&mut tx, self.org, self.person, Stage::Full, &origin).await?;
        tx.commit().await?;
        Ok(opened.text.expose().to_owned())
    }

    /// Writes a record of `who` in `table`, and gives its id; [`World::new_records`] does not return it.
    async fn record_of(&mut self, who: Uuid, table: RecordTable) -> Result<String, Box<dyn Error>> {
        let principal = PersonId::from_uuid(who).to_string();
        let mut record =
            AuditRecord::new(Uuid::new_v4(), table, "workspace.update", Outcome::Allowed);
        record.principal = Some(Party {
            id: &principal,
            name: None,
            kind: PrincipalKind::Person,
        });
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        write_record(&mut tx, &record).await?;
        tx.commit().await?;
        self.seen.insert(record.id);
        Ok(record.id.to_string())
    }

    /// Every record not returned before, oldest first.
    async fn new_records(&mut self) -> Result<Vec<Record>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        let rows: Vec<Record> = sqlx::query_as(
            "SELECT id, action, outcome, reason_class, support_id, operation FROM ( \
               SELECT id, at, action, outcome, reason_class, support_id, details ->> 'operation' AS operation \
               FROM audit_records \
               UNION ALL \
               SELECT id, at, action, outcome, reason_class, support_id, details ->> 'operation' \
               FROM org_audit_records) r ORDER BY at, id",
        )
        .fetch_all(&mut admin)
        .await?;
        Ok(rows
            .into_iter()
            .filter(|r| self.seen.insert(r.id))
            .collect())
    }

    /// One request, sent as `who`: the status and the body.
    async fn send(
        &mut self,
        method: &str,
        path: &str,
        who: Option<As<'_>>,
        extra: &str,
        body: &Value,
    ) -> Result<(u16, Value), Box<dyn Error>> {
        self.calls += 1;
        let who = match who {
            None => String::new(),
            Some(As::Token(text)) => format!("Authorization: Bearer {text}\r\n"),
            Some(As::Session(text)) => format!(
                "Cookie: {}={text}\r\nOrigin: {CONSOLE_URL}\r\nX-Krishiv-Csrf: 1\r\n",
                session::COOKIE
            ),
        };
        let key = match (method, extra.contains("Idempotency-Key")) {
            ("POST", false) => format!("Idempotency-Key: call-{}\r\n", self.calls),
            _ => String::new(),
        };
        let body = match body {
            Value::Null => String::new(),
            body => body.to_string(),
        };
        let mut stream = TcpStream::connect(self.public).await?;
        stream
            .write_all(
                format!(
                    "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n{who}{key}{extra}\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await?;
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(30), stream.read_to_string(&mut answer)).await??;
        let (head, body) = answer.split_once("\r\n\r\n").ok_or("no head")?;
        let status = head.split(' ').nth(1).ok_or("no status line")?.parse()?;
        Ok((status, serde_json::from_str(body).unwrap_or(Value::Null)))
    }

    /// The path of `entry` in the first workspace, `last` for its other parameter; `a/b` for a path with two others.
    fn path(&self, entry: &RouteEntry, last: &str) -> String {
        let mut out = String::new();
        let mut rest = entry.path;
        let mut others = last.split('/');
        while let Some((before, after)) = rest.split_once('{') {
            let (name, tail) = after.split_once('}').unwrap_or((after, ""));
            out.push_str(before);
            // The routes of one workspace of the organization name it last, so the caller may name another one.
            if name == "ws" && (before.ends_with("/w/") || last.is_empty()) {
                out.push_str(&WorkspaceId::from_uuid(self.ws).to_string());
            } else {
                out.push_str(others.next().unwrap_or(last));
            }
            rest = tail;
        }
        out + rest
    }

    /// The records a call with the support id left: those of no request (an operation's end) are not the call's.
    async fn of_the_call(&mut self) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        Ok(self
            .new_records()
            .await?
            .into_iter()
            .filter(|r| r.support_id.is_some())
            .map(|r| (r.action, r.outcome))
            .collect())
    }
}

/// The action of `entry`.
fn action(entry: &RouteEntry) -> &'static str {
    match entry.audit {
        Audit::ReadNotRecorded => "",
        Audit::Action(action) | Audit::AuditedRead(action) => action,
    }
}

/// The served operations that record and need a caller. A new one is called by the tests here too.
const OPERATIONS: usize = 167;

#[tokio::test]
async fn every_operation_refused_to_its_caller_leaves_one_denied_record() -> TestResult {
    let mut w = World::new().await?;
    // A token that may only read is refused every change; an audited read is refused to who has no role.
    let readers = [w.token(TokenScope::Read).await?, w.second_reader().await?];
    let (_, his) = w.ravi().await?;
    let mut wrong = Vec::new();
    let all = operations();
    assert_eq!(all.len(), OPERATIONS);
    for (n, (operation, entry)) in all.into_iter().enumerate() {
        // A read token may read a file, so this caller is not refused it.
        if operation == "read_file" {
            continue;
        }
        let path = w.path(entry, "any");
        // A workspace's trail is hidden from him with its workspace; the organization's is only refused.
        let (who, refused) = match entry.audit {
            Audit::AuditedRead(_) if entry.path.contains("{ws}") => (&his, 404),
            Audit::AuditedRead(_) => (&his, 403),
            _ => (&readers[n % readers.len()], 403),
        };
        let (status, body) = w
            .send(
                entry.method.as_str(),
                &path,
                Some(As::Token(who)),
                "",
                &Value::Null,
            )
            .await?;
        let left = w.of_the_call().await?;
        if status != refused || left != [(action(entry).to_owned(), "denied".to_owned())] {
            wrong.push(format!("{operation} {path}: {status} {left:?} {body}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    w.stop().await
}

/// What one call in a run of [`Run`] sends.
#[derive(Default)]
struct Call<'a> {
    /// The value of the path's last parameter, or of its last two as `a/b`.
    last: &'a str,
    body: Value,
    /// More header lines.
    extra: &'a str,
}

/// Calls one after the other, with what each should leave.
struct Run<'a> {
    w: &'a mut World,
    who: As<'a>,
    allowed: BTreeSet<&'static str>,
    failed: BTreeSet<&'static str>,
    wrong: Vec<String>,
}

impl Run<'_> {
    async fn call(
        &mut self,
        operation: &'static str,
        call: Call<'_>,
        outcome: &str,
        answer: Option<u16>,
    ) -> Result<Value, Box<dyn Error>> {
        let entry = *operations().get(operation).ok_or(operation)?;
        let path = self.w.path(entry, call.last);
        let (status, body) = self
            .w
            .send(
                entry.method.as_str(),
                &path,
                Some(self.who),
                call.extra,
                &call.body,
            )
            .await?;
        let left = self.w.of_the_call().await?;
        let action = action(entry);
        let records = audit_action(action).ok_or(action)?.records;
        let good = match outcome {
            "allowed" => (200..300).contains(&status),
            _ => answer.map_or(status >= 400, |expected| status == expected),
        };
        let expected = match records {
            AuditRecords::DeniedOnly => Vec::new(),
            AuditRecords::ReadOfOthers if outcome == "failed" => Vec::new(),
            // The calls here change one object each; an operation's end is asked for by `ends`.
            AuditRecords::One
            | AuditRecords::ReadOfOthers
            | AuditRecords::EachObject
            | AuditRecords::AcceptAndEnd { .. } => {
                let mut records = vec![(action.to_owned(), outcome.to_owned())];
                // An accept applies the change in the same call, and says how that went on a record of its own.
                if action == "proposal.accept" && outcome == "allowed" {
                    records.push(("proposal.apply".to_owned(), outcome.to_owned()));
                }
                records
            }
        };
        if !good || left != expected {
            self.wrong
                .push(format!("{operation} {path}: {status} {left:?} {body}"));
        }
        Ok(body)
    }

    /// A call that is made: the records the registry says.
    async fn made(
        &mut self,
        operation: &'static str,
        call: Call<'_>,
    ) -> Result<Value, Box<dyn Error>> {
        self.allowed.insert(operation);
        self.call(operation, call, "allowed", None).await
    }

    /// A call that is allowed and then fails.
    async fn fails(&mut self, operation: &'static str, call: Call<'_>) -> TestResult {
        self.failed.insert(operation);
        self.call(operation, call, "failed", None).await.map(|_| ())
    }

    /// A call that is allowed and then fails with `status`, so not for another reason.
    async fn fails_with(
        &mut self,
        status: u16,
        operation: &'static str,
        call: Call<'_>,
    ) -> TestResult {
        self.failed.insert(operation);
        self.call(operation, call, "failed", Some(status))
            .await
            .map(|_| ())
    }
}

/// A catalog of the caller's, for a tag to go on.
async fn tagged_catalog(w: &World) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let id = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'tagged', 'tagged', 'managed', $3, $3) RETURNING id",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.person)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// A call to the object `last`.
fn to(last: &str) -> Call<'_> {
    Call {
        last,
        ..Call::default()
    }
}

/// A call with a body.
fn with(last: &str, body: Value) -> Call<'_> {
    Call {
        last,
        body,
        ..Call::default()
    }
}

/// A call with a body under a version the object does not have.
fn stale(last: &str, body: Value) -> Call<'_> {
    Call {
        last,
        body,
        extra: "If-Match: \"99\"\r\n",
    }
}

/// The text of `body` at `field`.
fn text(body: &Value, field: &str) -> Result<String, Box<dyn Error>> {
    Ok(body[field]
        .as_str()
        .ok_or_else(|| format!("no `{field}`: {body}"))?
        .to_owned())
}

/// The served operations with no allowed call here: they need an authenticator, an operation that can be cancelled, a
/// second step, a running compute, an engine that answers a statement, a loaded signer and a workspace that could not be
/// made. The tests of their crates make them.
const WITHOUT_ALLOWED: [&str; 17] = [
    "add_passkey_finish",
    "cancel_operation",
    "cancel_org_operation",
    "create_compute_token",
    "create_statement_token",
    // `503` until the install has a secrets store; `platformd`'s `webhook_routes` tests make one over a double.
    "create_webhook",
    // The build declares no flag, so the three flag writes answer `404`; `flag_routes` tests them over its own.
    "delete_flag_rule",
    // Only a second credential may go, which needs an authenticator; the identity crate's tests delete one.
    "delete_my_credential",
    // Needs an engine that answers a statement; the dashboards crate's tests have one.
    "evaluate_alert",
    // Needs a deployment, which no route makes yet; the projects crate's `route/reads.rs` holds its record.
    "get_project_deployment_bundle",
    // Needs an uploaded tar, which these calls do not send; the projects crate's `route/plan.rs` holds its records.
    "plan_project_deployment",
    "regenerate_my_recovery_codes",
    // Names a passkey or a code app only, which need an authenticator; the identity crate's tests rename one.
    "rename_my_credential",
    "restart_compute",
    "retry_workspace",
    "set_flag_rule",
    "update_flag",
];

/// The served operations with no failing call here, and why.
const WITHOUT_FAILED: [&str; 38] = [
    // Fails only of an error of ours.
    "add_passkey_begin",
    // `404` for an agent that is not there; else only an error of ours.
    "admit_agent",
    // `404` for a request that is not there, was decided or has ended; else only an error of ours.
    "approve_device_request",
    // `400` for a value the tag does not take, before the write begins; else only an error of ours.
    "assign_tag",
    // `404` for a run that is not there; else only an error of ours: a run that is over answers as it is.
    "cancel_run",
    // Fails for an expired statement (`410`) and a compute that does not answer (`503`): the computes crate's tests.
    "cancel_statement",
    // `404` for a compute that is not there and `503` without a signer; else only an error of ours.
    "create_compute_token",
    // `404` for a service principal that is not there; else only an error of ours.
    "deactivate_service_principal",
    // `404` for a credential that is not there; else only an error of ours.
    "delete_agent_credential",
    // As under `WITHOUT_ALLOWED`: no declared flag.
    "delete_flag_rule",
    // `404` for a session or a token that is not the caller's; else only an error of ours.
    "delete_my_session",
    "delete_my_token",
    // `404` for a session that is not the caller's; else only an error of ours.
    "delete_notebook_session",
    // `404` for a token that is not the service principal's; else only an error of ours.
    "delete_service_token",
    // `404` for a tag that is not there or hidden; else only an error of ours.
    "delete_tag",
    // `404` for a rule that is not the service principal's; else only an error of ours.
    "delete_trust_rule",
    // As `approve_device_request`.
    "deny_device_request",
    // A question it cannot answer (`400`, `404`) leaves none on purpose: only an answer tells what a principal may do.
    "explain_access",
    // A read that fails answered nothing and leaves no record.
    "get_audit_record",
    "get_org_audit_record",
    "get_project_deployment_bundle",
    // `404` for a job that is not there; else only an error of ours: a paused job stays paused.
    "pause_job",
    // Its records are of the rows it makes, and a plan that fails makes none.
    "plan_project_deployment",
    // Fails above the purge safety stop, which one object reaches only beside running purges (`platformd`'s
    // `trash_routes` tests hold the `failed` record of a purge); else only an error of ours.
    "purge_object",
    // As `deactivate_service_principal`.
    "reactivate_service_principal",
    // As `admit_agent`.
    "remove_agent",
    // `404` for one who is not a member; else only an error of ours.
    "remove_member",
    // `404` for a principal that is no member; else only an error of ours.
    "remove_team_member",
    // Fails only of an error of ours.
    "resume_job",
    "revoke_my_sessions",
    // `404` for a person who is not there; else only an error of ours.
    "revoke_person_sessions",
    // As `get_audit_record`.
    "search_audit",
    "search_org_audit",
    "set_flag_rule",
    // `404` for a kernel that the caller may not stop; else only an error of ours.
    "stop_kernel",
    // `404` for a provider that is not there; else only an error of ours: a check that does not pass is its answer.
    "test_oidc_provider",
    // `404` for a tag that is not on the object; else only an error of ours.
    "unassign_tag",
    // As under `WITHOUT_ALLOWED`: no declared flag.
    "update_flag",
];

/// The catalog's writes over the REST API (drops, schema and catalog create, comment changes of catalogs and schemas,
/// rename) and a branch's create and discard, which have no call here yet. `platformd`'s `browse_routes` and
/// `branch_routes` tests hold the records of their allowed and refused calls. A failed call of one (a stale
/// `If-Match`, a name taken) leaves no record yet: when it does, its calls come here and this list goes.
const CATALOG: [&str; 12] = [
    "create_branch",
    "create_catalog",
    "create_schema",
    "discard_branch",
    "drop_catalog",
    "drop_object",
    "drop_schema",
    "mute_table_stats",
    "patch_catalog",
    "patch_schema",
    "rename_object",
    "unmute_table_stats",
];

/// Catalog rows of the first workspace for the catalog's calls, made in SQL and dropped through the trash. Each pair
/// is one the call takes and one it refuses after the access check: a twin's name is taken by a live row, and a big
/// one holds more tables than the purge safety stop.
struct Lake {
    /// A live view.
    notes: String,
    /// Dropped catalogs, schemas and views: one to undrop and a twin.
    catalogs: [String; 2],
    schemas: [String; 2],
    views: [String; 2],
    /// Dropped catalogs and schemas: an empty one and a big one.
    purged_catalogs: [String; 2],
    purged_schemas: [String; 2],
    /// A dropped view to purge.
    gone: String,
}

impl Lake {
    async fn new(w: &World) -> Result<Self, Box<dyn Error>> {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let mut lake = Rows { tx: &mut tx, w };
        let main = lake.catalog("lake").await?;
        let sales = lake.schema(main, "sales").await?;
        let notes = lake.object(sales, "notes").await?;
        let mut catalogs = Vec::new();
        for name in ["c_back", "c_twin", "c_gone", "c_big"] {
            let id = lake.catalog(name).await?;
            if name == "c_big" {
                let big = lake.schema(id, "big").await?;
                lake.tables(big).await?;
            }
            lake.drop(Level::Catalog, id).await?;
            catalogs.push(id);
        }
        let mut schemas = Vec::new();
        for name in ["s_back", "s_twin", "s_gone", "s_big"] {
            let id = lake.schema(main, name).await?;
            if name == "s_big" {
                lake.tables(id).await?;
            }
            lake.drop(Level::Schema, id).await?;
            schemas.push(id);
        }
        let mut views = Vec::new();
        for name in ["v_back", "v_twin", "v_gone"] {
            let id = lake.object(sales, name).await?;
            lake.drop(Level::Object, id).await?;
            views.push(id);
        }
        // The twins' names, live again.
        lake.catalog("c_twin").await?;
        lake.schema(main, "s_twin").await?;
        lake.object(sales, "v_twin").await?;
        tx.commit().await?;
        let text = |ids: &[Uuid]| -> [String; 2] { [ids[0].to_string(), ids[1].to_string()] };
        Ok(Self {
            notes: notes.to_string(),
            catalogs: text(&catalogs[..2]),
            schemas: text(&schemas[..2]),
            views: text(&views[..2]),
            purged_catalogs: text(&catalogs[2..]),
            purged_schemas: text(&schemas[2..]),
            gone: views[2].to_string(),
        })
    }
}

/// Makes and drops catalog rows in one transaction.
struct Rows<'a> {
    tx: &'a mut TenantTx,
    w: &'a World,
}

impl Rows<'_> {
    async fn catalog(&mut self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        Ok(sqlx::query_scalar(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $3, 'managed', $4, $4) RETURNING id",
        )
        .bind(self.w.org)
        .bind(self.w.ws)
        .bind(name)
        .bind(self.w.person)
        .fetch_one(&mut **self.tx)
        .await?)
    }

    async fn schema(&mut self, catalog: Uuid, name: &str) -> Result<Uuid, Box<dyn Error>> {
        Ok(sqlx::query_scalar(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $4, $5, $5) RETURNING id",
        )
        .bind(self.w.org)
        .bind(self.w.ws)
        .bind(catalog)
        .bind(name)
        .bind(self.w.person)
        .fetch_one(&mut **self.tx)
        .await?)
    }

    /// A view.
    async fn object(&mut self, schema: Uuid, name: &str) -> Result<Uuid, Box<dyn Error>> {
        Ok(sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'view', 'relation', $4, $4, $5, $5) RETURNING id",
        )
        .bind(self.w.org)
        .bind(self.w.ws)
        .bind(schema)
        .bind(name)
        .bind(self.w.person)
        .fetch_one(&mut **self.tx)
        .await?)
    }

    /// One table more than the purge safety stop.
    async fn tables(&mut self, schema: Uuid) -> Result<(), Box<dyn Error>> {
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             SELECT $1, $2, gen_random_uuid(), $3, 'table', 'relation', 't' || n, 't' || n, $4, $4 \
             FROM generate_series(1, $5::bigint + 1) n",
        )
        .bind(self.w.org)
        .bind(self.w.ws)
        .bind(schema)
        .bind(self.w.person)
        .bind(STOP_OBJECTS)
        .execute(&mut **self.tx)
        .await?;
        Ok(())
    }

    /// Drops `id` with what lies in it.
    async fn drop(&mut self, level: Level, id: Uuid) -> Result<(), Box<dyn Error>> {
        let (by, now, period) = (
            self.w.person,
            Timestamp::now(),
            SignedDuration::from_hours(168),
        );
        let trash = trash();
        match level {
            Level::Catalog => trash.drop_catalog(self.tx, id, true, by, now, period).await,
            Level::Schema => trash.drop_schema(self.tx, id, true, by, now, period).await,
            Level::Object => trash.drop_object(self.tx, id, by, now, period).await,
        }?;
        Ok(())
    }
}

/// The operations on a volume's files, which have no call here: a folder install takes no upload, so there is no file
/// to call them on. The catalog crate's route tests hold the records of their allowed and failed calls.
const FILES: [&str; 7] = [
    "abort_file_upload",
    "complete_file_upload",
    "delete_file",
    "move_file",
    "read_file",
    "restore_file",
    "start_file_upload",
];

/// A thread of its own with a big stack: the run starts the whole server in a debug build, and the frames of that
/// start-up outgrow a test thread's 2 MiB whenever the server gains a mount.
#[test]
fn every_operation_leaves_the_records_the_registry_says() -> TestResult {
    let run = std::thread::Builder::new()
        .name("every-operation".to_owned())
        .stack_size(64 << 20)
        .spawn(|| -> Result<(), String> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            runtime
                .block_on(Box::pin(every_operation_leaves_records()))
                .map_err(|e| e.to_string())
        })?;
    run.join()
        .map_err(|_| "the run panicked")?
        .map_err(Into::into)
}

/// The job and run operations. No scheduler runs, so a run stays queued until it is cancelled.
async fn jobs(run: &mut Run<'_>) -> TestResult {
    let job = json!({"name": "nightly", "definition": {"tasks": [
        {"key": "load", "kind": "sql", "statements": ["SELECT 1"]}]}});
    run.made("create_job", with("", job.clone())).await?;
    run.fails("create_job", with("", job)).await?;
    run.made("update_job", with("nightly", json!({"name": "daily"})))
        .await?;
    run.fails("update_job", stale("daily", json!({"name": "weekly"})))
        .await?;
    run.made("pause_job", to("daily")).await?;
    run.made("resume_job", to("daily")).await?;
    let unknown = json!({"parameters": {"nothing": "x"}});
    run.fails("run_job", with("daily", unknown)).await?;
    let queued = run.made("run_job", to("daily")).await?;
    let id = text(&queued, "id")?;
    run.fails("repair_run", to(&id)).await?;
    run.made("cancel_run", to(&id)).await?;
    run.made("repair_run", to(&id)).await?;
    // Nothing is deleted while a run is not over.
    run.made("cancel_run", to(&id)).await?;
    run.fails("delete_job", stale("daily", Value::Null)).await?;
    run.made("delete_job", to("daily")).await?;
    Ok(())
}

#[expect(clippy::too_many_lines, reason = "one run over every served operation")]
async fn every_operation_leaves_records() -> TestResult {
    let mut w = World::new().await?;
    let cookie = w.session().await?;
    let current = w.token(TokenScope::Write).await?;
    let home = WorkspaceId::from_uuid(w.ws).to_string();
    let mut run = Run {
        w: &mut w,
        who: As::Session(&cookie),
        allowed: BTreeSet::new(),
        failed: BTreeSet::new(),
        wrong: Vec::new(),
    };

    // The caller's own.
    run.made("update_me", with("", json!({"theme": "dark"})))
        .await?;
    run.fails("update_me", stale("", json!({"theme": "light"})))
        .await?;
    let made = run
        .made(
            "create_my_token",
            with("", json!({"name": "ci", "scope": "read"})),
        )
        .await?;
    let late = json!({"name": "late", "scope": "read", "expires_at": "2001-01-01T00:00:00Z"});
    run.fails("create_my_token", with("", late)).await?;
    run.made("delete_my_token", to(&text(&made["token"], "id")?))
        .await?;
    run.who = As::Token(&current);
    run.made("delete_my_current_token", to("")).await?;
    run.who = As::Session(&cookie);
    // A session is no token.
    run.fails("delete_my_current_token", to("")).await?;
    // There is no second step the codes would replace.
    run.fails("regenerate_my_recovery_codes", to("")).await?;
    let begun = run.made("add_passkey_begin", to("")).await?;
    let credential = json!({"id": "AA", "rawId": "AA", "type": "public-key",
                            "response": {"clientDataJSON": "AA", "attestationObject": "AA"}});
    let finish =
        json!({"challenge_id": begun["challenge_id"], "credential": credential, "name": "Laptop"});
    run.fails("add_passkey_finish", with("", finish)).await?;
    for operation in ["approve_device_request", "deny_device_request"] {
        let (_, body) = run
            .w
            .send(
                "POST",
                "/api/v1/auth/device",
                None,
                "",
                &json!({"client_name": "krishiv"}),
            )
            .await?;
        run.w.new_records().await?;
        let code = text(&body, "user_code")?;
        run.made(operation, to(&code)).await?;
    }
    let (_, client) = run
        .w
        .send(
            "POST",
            "/api/v1/auth/clients",
            None,
            "",
            &json!({"client_name": "an editor", "redirect_uris": ["http://127.0.0.1/callback"]}),
        )
        .await?;
    run.w.new_records().await?;
    let asked = |id: &str| {
        json!({"allow": false, "request": {
            "response_type": "code", "client_id": id, "redirect_uri": "http://127.0.0.1/callback",
            "code_challenge": "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
            "code_challenge_method": "S256", "resource": format!("{CONSOLE_URL}/w/{home}/mcp"),
        }})
    };
    run.made(
        "decide_client_consent",
        with("", asked(&text(&client, "client_id")?)),
    )
    .await?;
    run.fails("decide_client_consent", with("", asked("not-registered")))
        .await?;

    // The organization and its workspaces.
    run.made("update_organization", with("", json!({"name": "Acme Two"})))
        .await?;
    run.fails("update_organization", stale("", json!({"name": "Acme"})))
        .await?;
    run.made(
        "set_org_setting",
        with("session.idle_minutes", json!({"value": 60})),
    )
    .await?;
    run.fails(
        "set_org_setting",
        stale("session.idle_minutes", json!({"value": 30})),
    )
    .await?;
    run.made(
        "set_organization_quotas",
        with("", json!({"compute_vcpus": 64})),
    )
    .await?;
    run.fails(
        "set_organization_quotas",
        stale("", json!({"compute_vcpus": 8})),
    )
    .await?;
    // Nothing answers at a name under `.invalid`, so the test's checks do not pass.
    let idp = || {
        json!({"name": "Okta", "issuer": "https://idp.invalid", "client_id": "krishiv",
               "client_secret_ref": "env:OIDC", "owns_email_domains": false})
    };
    let provider = run.made("create_oidc_provider", with("", idp())).await?;
    let provider = text(&provider, "id")?;
    run.fails("create_oidc_provider", with("", idp())).await?;
    run.made("test_oidc_provider", to(&provider)).await?;
    run.made(
        "update_oidc_provider",
        with(&provider, json!({"name": "Okta SSO"})),
    )
    .await?;
    run.fails(
        "update_oidc_provider",
        stale(&provider, json!({"name": "Okta"})),
    )
    .await?;
    run.fails("delete_oidc_provider", stale(&provider, Value::Null))
        .await?;
    run.made("delete_oidc_provider", to(&provider)).await?;
    let making = run
        .made("create_workspace", with("", json!({"name": "sales"})))
        .await?;
    // The making of a workspace cannot be cancelled.
    run.fails("cancel_org_operation", to(&text(&making, "id")?))
        .await?;
    run.fails("create_workspace", with("", json!({"name": "Sales"})))
        .await?;
    run.made("update_workspace", with(&home, json!({"name": "first"})))
        .await?;
    run.fails("update_workspace", stale(&home, json!({"name": "second"})))
        .await?;
    run.fails("retry_workspace", to(&home)).await?;
    run.made(
        "set_workspace_setting",
        with("run_code", json!({"value": true})),
    )
    .await?;
    run.fails(
        "set_workspace_setting",
        stale("run_code", json!({"value": false})),
    )
    .await?;

    // Agents, their credentials and the workspaces that admit them.
    let owner = json!({"kind": "person", "id": PersonId::from_uuid(run.w.person).to_string()});
    let reporter = json!({"name": "reporter", "owner": owner, "purpose": "Weekly numbers"});
    let agent = run.made("create_agent", with("", reporter.clone())).await?;
    let agent = text(&agent, "id")?;
    run.fails("create_agent", with("", reporter)).await?;
    run.made(
        "update_agent",
        with(&agent, json!({"purpose": "Daily numbers"})),
    )
    .await?;
    run.fails("update_agent", stale(&agent, json!({"purpose": "None"})))
        .await?;
    let credential = run
        .made("create_agent_credential", with(&agent, json!({})))
        .await?;
    let late = json!({"expires_at": "2001-01-01T00:00:00Z"});
    run.fails("create_agent_credential", with(&agent, late))
        .await?;
    let credential = text(&credential, "id")?;
    run.made(
        "delete_agent_credential",
        to(&format!("{agent}/{credential}")),
    )
    .await?;
    run.made("admit_agent", with("", json!({"agent": agent})))
        .await?;
    run.made("remove_agent", to(&agent)).await?;
    let why = json!({"reason": "It asks too much"});
    run.made("suspend_agent", with(&agent, why)).await?;
    run.made("resume_agent", to(&agent)).await?;
    let too_long = json!({"reason": "x".repeat(501)});
    run.fails("suspend_agent", with(&agent, too_long)).await?;
    let team = Uuid::now_v7();
    let mut admin = run.w.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'team', 'Agent owners', 'agent owners')",
    )
    .bind(run.w.org)
    .bind(team)
    .execute(&mut admin)
    .await?;
    let to_team = json!({"owner": {"kind": "team", "id": TeamId::from_uuid(team).to_string()}});
    run.made("transfer_agent", with(&agent, to_team)).await?;
    // No person has the team's id.
    let nobody = json!({"owner": {"kind": "person", "id": PersonId::from_uuid(team).to_string()}});
    run.fails("transfer_agent", with(&agent, nobody)).await?;
    // The team has no members, so nobody answers for the agent.
    run.made("suspend_agent", with(&agent, json!({}))).await?;
    run.fails("resume_agent", to(&agent)).await?;
    run.fails("delete_agent", stale(&agent, Value::Null))
        .await?;
    run.made("delete_agent", to(&agent)).await?;

    // What time costs: the declared tag keys and a budget.
    let keys = |key: &str| json!({"keys": [{"key": key}]});
    run.made("declare_cost_tags", with("", keys("team")))
        .await?;
    run.fails("declare_cost_tags", stale("", keys("project")))
        .await?;
    let budget = || json!({"name": "all", "scope": {"kind": "workspace"}, "unit": "core_hours", "amount": 100});
    let made = run.made("create_budget", with("", budget())).await?;
    let id = text(&made, "id")?;
    run.fails("create_budget", with("", budget())).await?;
    run.made("update_budget", with(&id, json!({"amount": 200})))
        .await?;
    run.fails("update_budget", stale(&id, json!({"amount": 300})))
        .await?;
    run.fails("delete_budget", stale(&id, Value::Null)).await?;
    run.made("delete_budget", to(&id)).await?;

    // The people, the teams and the service principals.
    let ben = json!({"name": "Ben", "email": "ben@example.com"});
    let added = run.made("add_person", with("", ben.clone())).await?;
    let person = text(&added["person"], "id")?;
    run.fails("add_person", with("", ben.clone())).await?;
    run.made("update_person", with(&person, json!({"name": "Ben Ito"})))
        .await?;
    run.fails("update_person", stale(&person, json!({"name": "Ben"})))
        .await?;
    run.made("reinvite_person", to(&person)).await?;
    run.made("revoke_person_sessions", to(&person)).await?;
    // The caller is active already, and the last admin.
    let caller = PersonId::from_uuid(run.w.person).to_string();
    run.fails("reinvite_person", to(&caller)).await?;
    run.fails("deactivate_person", with(&caller, json!({})))
        .await?;
    run.made("deactivate_person", with(&person, json!({})))
        .await?;
    run.made("reactivate_person", to(&person)).await?;
    // Only a person who has enrolled has credentials to reset, and nobody resets their own.
    let mut tx = run.w.db.store.organization(run.w.org).await?;
    sqlx::query("UPDATE principals SET state = 'active' WHERE org_id = $1 AND email_key = 'ben@example.com'")
        .bind(run.w.org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    run.fails("reset_person_credentials", to(&caller)).await?;
    run.made("reset_person_credentials", to(&person)).await?;
    run.made("deactivate_person", with(&person, json!({})))
        .await?;
    // Another person has the address now.
    run.made("add_person", with("", ben)).await?;
    run.fails("reactivate_person", to(&person)).await?;

    let made = run
        .made("create_service_principal", with("", json!({"name": "ci"})))
        .await?;
    let robot = text(&made, "id")?;
    run.fails("create_service_principal", with("", json!({"name": ""})))
        .await?;
    run.made(
        "update_service_principal",
        with(&robot, json!({"name": "deploys"})),
    )
    .await?;
    run.fails(
        "update_service_principal",
        stale(&robot, json!({"name": "ci"})),
    )
    .await?;
    let made = run
        .made(
            "create_service_token",
            with(&robot, json!({"name": "ci", "scope": "read"})),
        )
        .await?;
    let late = json!({"name": "late", "scope": "read", "expires_at": "2001-01-01T00:00:00Z"});
    run.fails("create_service_token", with(&robot, late))
        .await?;
    let of_robot = format!("{robot}/{}", text(&made["token"], "id")?);
    run.made("delete_service_token", to(&of_robot)).await?;
    let github = json!({
        "provider": "github",
        "claims": {"repository_id": "1", "repository_owner_id": "2", "ref": "refs/heads/main"},
        "scope": "run",
    });
    let made = run
        .made("create_trust_rule", with(&robot, github.clone()))
        .await?;
    let mut endless = github;
    endless["expires_at"] = json!("2001-01-01T00:00:00Z");
    run.fails("create_trust_rule", with(&robot, endless))
        .await?;
    let rule = format!("{robot}/{}", text(&made["rule"], "id")?);
    run.made("delete_trust_rule", to(&rule)).await?;

    let made = run
        .made("create_team", with("", json!({"name": "Data"})))
        .await?;
    let team = text(&made, "id")?;
    run.fails("create_team", with("", json!({"name": "data"})))
        .await?;
    run.made("update_team", with(&team, json!({"name": "Data-people"})))
        .await?;
    run.fails("update_team", stale(&team, json!({"name": "Data"})))
        .await?;
    let member = json!({"principal": robot});
    run.made("add_team_member", with(&team, member.clone()))
        .await?;
    run.fails("add_team_member", with(&team, member)).await?;
    run.made("remove_team_member", to(&format!("{team}/{robot}")))
        .await?;
    run.fails("delete_team", stale(&team, Value::Null)).await?;
    run.made("delete_team", to(&team)).await?;

    run.made("deactivate_service_principal", to(&robot)).await?;
    run.made("reactivate_service_principal", to(&robot)).await?;
    run.fails("delete_service_principal", stale(&robot, Value::Null))
        .await?;
    run.made("delete_service_principal", to(&robot)).await?;

    // Computes, what runs on them and the operations they start.
    let etl = json!({"name": "etl", "size": "XS"});
    let keyed = || Call {
        body: etl.clone(),
        extra: "Idempotency-Key: create-etl\r\n",
        ..Call::default()
    };
    run.made("create_compute", keyed()).await?;
    // A replay of the same call leaves nothing.
    let path = format!("/api/v1/w/{home}/computes");
    let (status, _) = run
        .w
        .send("POST", &path, Some(run.who), keyed().extra, &etl)
        .await?;
    // Only the call's own records: an earlier operation's end may land meanwhile, and `ends` holds those.
    assert_eq!((status, run.w.of_the_call().await?), (201, Vec::new()));
    run.fails("create_compute", with("", etl.clone())).await?;
    run.made("update_compute", with("etl", json!({"idle_timeout": 120})))
        .await?;
    run.fails("update_compute", stale("etl", json!({"idle_timeout": 60})))
        .await?;
    run.fails("restart_compute", to("etl")).await?;
    let started = run.made("start_compute", to("etl")).await?;
    run.fails("cancel_operation", to(&text(&started, "id")?))
        .await?;
    // It ends the start as well as itself.
    run.made("stop_compute", to("etl")).await?;
    run.made("resize_compute", with("etl", json!({"size": "S"})))
        .await?;
    // A compute its user stopped does not start for a statement; a new one does.
    let bi = json!({"name": "bi", "size": "XS"});
    run.made("create_compute", with("", bi)).await?;
    run.fails(
        "run_statement",
        with("", json!({"compute": "etl", "text": "SELECT 1"})),
    )
    .await?;
    let statement = json!({"compute": "bi", "text": "SELECT 1"});
    let statement = run.made("run_statement", with("", statement)).await?;
    run.made("cancel_statement", to(&text(&statement, "id")?))
        .await?;
    // Krishiv does not run a registered server. This install makes none, so a compute's row is turned into one.
    let theirs = json!({"name": "theirs", "size": "S"});
    let theirs = run.made("create_compute", with("", theirs)).await?;
    let mut admin = run.w.db.connect_admin().await?;
    sqlx::query(
        "UPDATE computes SET backend = 'registered', url = 'sc://spark.example:15002/;use_ssl=true', \
         idle_timeout = NULL WHERE name_key = 'theirs'",
    )
    .execute(&mut admin)
    .await?;
    // A registered server's statements are its own, so no statement token: `409 KRISHIV_STATEMENTS_UNAVAILABLE`.
    run.fails_with(409, "create_statement_token", to(&text(&theirs, "id")?))
        .await?;
    run.fails("start_compute", to("theirs")).await?;
    run.fails("stop_compute", to("theirs")).await?;
    run.fails("resize_compute", with("theirs", json!({"size": "XS"})))
        .await?;
    run.fails("delete_compute", stale("etl", Value::Null))
        .await?;
    run.made("delete_compute", to("etl")).await?;
    notebook_calls::run(&mut run, "bi").await?;

    // A compute policy: one per subject, so a second is refused.
    let subject = PersonId::from_uuid(run.w.person).to_string();
    let small = json!({"subject": subject, "max_size": "S"});
    let policy = run
        .made("create_compute_policy", with("", small.clone()))
        .await?;
    let policy = text(&policy, "id")?;
    run.fails("create_compute_policy", with("", small)).await?;
    run.fails(
        "update_compute_policy",
        stale(&policy, json!({"max_size": "XS"})),
    )
    .await?;
    run.made(
        "update_compute_policy",
        with(&policy, json!({"max_size": "XS"})),
    )
    .await?;
    run.fails("delete_compute_policy", stale(&policy, Value::Null))
        .await?;
    run.made("delete_compute_policy", to(&policy)).await?;
    // Another catalog has the name of the samples'.
    sqlx::query(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'samples', 'samples', 'managed', $3, $3)",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(run.w.person)
    .execute(&mut admin)
    .await?;
    run.fails("install_samples", to("")).await?;
    sqlx::query("DELETE FROM catalogs WHERE name_key = 'samples'")
        .execute(&mut admin)
        .await?;
    run.made("install_samples", to("")).await?;

    // What the workspace wrote about its tables: a second item of the name is refused, and so is a change from an
    // old version.
    let term = |definition: &str| {
        json!({
            "name": "Churn", "source": "the data team", "published": true,
            "document": {"kind": "term", "definition": definition},
        })
    };
    let item = run
        .made("create_context_item", with("", term("Customers who left.")))
        .await?;
    let item = text(&item, "id")?;
    run.fails("create_context_item", with("", term("Another meaning.")))
        .await?;
    run.made("update_context_item", with(&item, term("Who left.")))
        .await?;
    run.fails("update_context_item", stale(&item, term("Who stayed.")))
        .await?;
    run.fails("delete_context_item", stale(&item, Value::Null))
        .await?;
    run.made("delete_context_item", to(&item)).await?;
    // A governed tag: a second tag of the key is refused, and so is a change that removes a value in use.
    let pii = json!({"key": "pii", "allowed_values": ["email", "phone"]});
    let tag = run.made("create_tag", with("", pii.clone())).await?;
    let tag = text(&tag, "id")?;
    run.fails("create_tag", with("", pii)).await?;
    run.made(
        "update_tag",
        with(&tag, json!({"description": "Personal data."})),
    )
    .await?;
    let on = format!("catalog/{}/{tag}", tagged_catalog(run.w).await?);
    run.made("assign_tag", with(&on, json!({"value": "phone"})))
        .await?;
    run.fails(
        "update_tag",
        with(&tag, json!({"allowed_values": ["email"]})),
    )
    .await?;
    run.made("unassign_tag", to(&on)).await?;
    run.made("delete_tag", to(&tag)).await?;
    // The saved queries and the dashboards.
    let query = |sql: &str| json!({"version": 1, "title": "Sales", "sql": sql});
    let board = |title: &str| json!({"version": 1, "title": title, "panels": []});
    for (operations, first, second) in [
        (
            [
                "create_saved_query",
                "update_saved_query",
                "restore_saved_query",
                "delete_saved_query",
            ],
            query("SELECT 1"),
            query("SELECT 2"),
        ),
        (
            [
                "create_dashboard",
                "update_dashboard",
                "restore_dashboard",
                "delete_dashboard",
            ],
            board("One"),
            board("Two"),
        ),
    ] {
        let [create, update, restore, delete] = operations;
        let body = json!({"name": "sales", "document": first});
        let made = run.made(create, with("", body.clone())).await?;
        let id = text(&made, "id")?;
        run.fails_with(409, create, with("", body)).await?;
        let body = json!({"document": second});
        run.made(update, with(&id, body.clone())).await?;
        run.fails_with(412, update, stale(&id, body)).await?;
        let body = json!({"number": 1});
        run.made(restore, with(&id, body.clone())).await?;
        run.fails_with(412, restore, stale(&id, body)).await?;
        if create == "create_dashboard" {
            run.made("run_dashboard", with(&id, json!({}))).await?;
            // A variable the dashboard does not have.
            let body = json!({"variables": {"nobody": "1"}});
            run.fails_with(400, "run_dashboard", with(&id, body))
                .await?;
        }
        run.fails_with(412, delete, stale(&id, Value::Null)).await?;
        run.made(delete, to(&id)).await?;
    }

    // The catalog's comment change, and the trash's undrops and purges.
    let lake = Lake::new(run.w).await?;
    run.made("patch_object", with(&lake.notes, json!({"comment": "raw"})))
        .await?;
    run.fails("patch_object", stale(&lake.notes, json!({"comment": "x"})))
        .await?;
    for (operation, [back, twin]) in [
        ("undrop_catalog", &lake.catalogs),
        ("undrop_schema", &lake.schemas),
        ("undrop_object", &lake.views),
    ] {
        run.made(operation, with(back, json!({}))).await?;
        // A live one has its name.
        run.fails(operation, with(twin, json!({}))).await?;
    }
    for (operation, [gone, big]) in [
        ("purge_catalog", &lake.purged_catalogs),
        ("purge_schema", &lake.purged_schemas),
    ] {
        run.made(operation, to(gone)).await?;
        // Above the purge safety stop.
        run.fails(operation, to(big)).await?;
    }
    run.made("purge_object", to(&lake.gone)).await?;
    // Who may do what, for Ravi and the team Data, neither of them in the workspace.
    let (ravi, data) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) VALUES \
         ($1, $2, 'person', 'Ravi', 'ravi', 'ravi@example.com', 'ravi@example.com', 'active'), \
         ($1, $3, 'team', 'Data', 'data', NULL, NULL, 'active')",
    )
    .bind(run.w.org)
    .bind(ravi)
    .bind(data)
    .execute(&mut admin)
    .await?;
    let person = PersonId::from_uuid(ravi).to_string();
    let team = TeamId::from_uuid(data).to_string();
    // His id as a service principal's, which he is not.
    let nobody = ServicePrincipalId::from_uuid(ravi).to_string();
    let grant = |object: &str, grantee: &str, verb: &str| {
        with(
            "",
            json!({"object": object, "grantee": grantee, "verbs": [verb]}),
        )
    };
    // A member for a moment: the grants below need no membership, and the refused role needs its absence.
    let member = || with("", json!({"principal": person}));
    run.made("add_member", member()).await?;
    run.fails("add_member", member()).await?;
    run.made("remove_member", to(&person)).await?;
    let here = format!("workspace/{home}");
    run.made("add_grants", grant(&here, &person, "USE")).await?;
    run.fails("add_grants", grant(&here, &nobody, "USE"))
        .await?;
    run.made(
        "explain_access",
        with(
            "",
            json!({"principal": person, "verb": "USE", "object": here}),
        ),
    )
    .await?;
    run.made("remove_grants", grant(&here, &person, "USE"))
        .await?;
    run.fails("remove_grants", grant(&here, &nobody, "USE"))
        .await?;
    let the_team = format!("team/{team}");
    run.made("add_org_grants", grant(&the_team, &person, "MANAGE"))
        .await?;
    run.fails("add_org_grants", grant(&the_team, &nobody, "MANAGE"))
        .await?;
    run.made("remove_org_grants", grant(&the_team, &person, "MANAGE"))
        .await?;
    run.fails("remove_org_grants", grant(&the_team, &nobody, "MANAGE"))
        .await?;
    run.made(
        "set_role_binding",
        with(&team, json!({"roles": ["viewer"]})),
    )
    .await?;
    // Only a member of the workspace has a role there.
    run.fails(
        "set_role_binding",
        with(&person, json!({"roles": ["viewer"]})),
    )
    .await?;
    // A new admin of the organization needs a credential the sign-in setting accepts.
    run.fails(
        "set_org_role_binding",
        with(&person, json!({"roles": ["org_admin"]})),
    )
    .await?;
    let mut tx = run.w.db.store.organization(run.w.org).await?;
    sqlx::query(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id) \
         VALUES ($1, $2, $3, 'passkey', '\\x00', uuid_send($2))",
    )
    .bind(run.w.org)
    .bind(Uuid::new_v4())
    .bind(ravi)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    run.made(
        "set_org_role_binding",
        with(&person, json!({"roles": ["org_admin"]})),
    )
    .await?;
    // Only a person is an admin of the organization.
    run.fails(
        "set_org_role_binding",
        with(&team, json!({"roles": ["org_admin"]})),
    )
    .await?;

    // The trail, and a record of it that is another person's (Ravi's, from above).
    run.w.new_records().await?;
    for (table, search, get) in [
        (RecordTable::Workspace, "search_audit", "get_audit_record"),
        (
            RecordTable::Organization,
            "search_org_audit",
            "get_org_audit_record",
        ),
    ] {
        let his = run.w.record_of(ravi, table).await?;
        let listed = run.made(search, to("")).await?;
        let found = listed["items"]
            .as_array()
            .and_then(|all| {
                all.iter()
                    .find(|r| r["id"].as_str().is_some_and(|id| id.ends_with(&his)))
            })
            .ok_or_else(|| format!("no record of Ravi's: {listed}"))?;
        assert_eq!(found["principal"]["name"], "Ravi");
        run.made(get, to(&text(found, "id")?)).await?;
    }
    // A proposal of the caller's own, put in by SQL: only an agent files one, and its route is under `/api/mcp`.
    let proposal = Uuid::now_v7();
    let mut tx = run.w.db.store.workspace(run.w.org, run.w.ws).await?;
    sqlx::query(
        "INSERT INTO proposals \
             (org_id, workspace_id, id, kind, proposer_id, proposer_name, source, summary, target, object_type, \
              object_id, verb, payload, payload_sha256, payload_bytes, expires_at) \
         VALUES ($1, $2, $3, 'api', $4, 'Asha Rao', 'mcp', 'Start etl', 'start_compute', 'workspace', 'w', 'use', \
                 '{}', decode(repeat('00', 32), 'hex'), 2, now() + interval '1 day')",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(proposal)
    .bind(run.w.person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let withdraw = ProposalId::from_uuid(proposal).to_string();
    run.made("withdraw_proposal", to(&withdraw)).await?;
    run.fails("withdraw_proposal", to(&withdraw)).await?;
    // Another two, to decide on. The accepted one names no operation that can be applied, so it ends `failed`.
    for (operation, body) in [("accept_proposal", "a"), ("reject_proposal", "r")] {
        let proposal = Uuid::now_v7();
        let mut tx = run.w.db.store.workspace(run.w.org, run.w.ws).await?;
        sqlx::query(
            "INSERT INTO proposals \
                 (org_id, workspace_id, id, kind, proposer_id, proposer_name, source, summary, target, object_type, \
                  object_id, verb, payload, payload_sha256, payload_bytes, expires_at) \
             VALUES ($1, $2, $3, 'api', $4, 'helper', 'mcp', $5, 'start_compute', 'workspace', $6, 'manage', \
                     '{}', decode(repeat('00', 32), 'hex'), 2, now() + interval '1 day')",
        )
        .bind(run.w.org)
        .bind(run.w.ws)
        .bind(proposal)
        .bind(Uuid::now_v7())
        .bind(body)
        .bind(WorkspaceId::from_uuid(run.w.ws).to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let id = ProposalId::from_uuid(proposal).to_string();
        run.made(operation, to(&id)).await?;
        run.fails(operation, to(&id)).await?;
    }
    // A webhook, put in as the create would: the server here has no secrets store to make its secret.
    let webhook = Uuid::now_v7();
    let mut tx = run.w.db.store.workspace(run.w.org, run.w.ws).await?;
    sqlx::query(
        "INSERT INTO webhook_endpoints \
             (org_id, workspace_id, id, name, name_key, url, event_types, secret_ref, position, owner_id) \
         VALUES ($1, $2, $3, 'hook', 'hook', 'https://hooks.example.com/', '{a.b}', 'none', 0, $4)",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(webhook)
    .bind(ravi)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let webhook = WebhookId::from_uuid(webhook).to_string();
    run.fails(
        "create_webhook",
        with(
            "",
            json!({"name": "other", "url": "http://hooks.example.com/", "events": ["a.b"]}),
        ),
    )
    .await?;
    run.made("update_webhook", with(&webhook, json!({"state": "paused"})))
        .await?;
    run.fails(
        "update_webhook",
        stale(&webhook, json!({"state": "active"})),
    )
    .await?;
    run.fails("delete_webhook", stale(&webhook, Value::Null))
        .await?;
    run.made("delete_webhook", to(&webhook)).await?;

    // An alert rule.
    let rule = json!({"name": "Slow", "kind": "query_long", "params": {"seconds": 60}});
    let made = run.made("create_alert_rule", with("", rule)).await?;
    let rule = text(&made, "id")?;
    run.fails(
        "create_alert_rule",
        with("", json!({"name": "", "kind": "query_long"})),
    )
    .await?;
    run.made("update_alert_rule", with(&rule, json!({"enabled": false})))
        .await?;
    run.fails("update_alert_rule", stale(&rule, json!({"enabled": true})))
        .await?;
    run.fails("delete_alert_rule", stale(&rule, Value::Null))
        .await?;
    run.made("delete_alert_rule", to(&rule)).await?;

    // A flag an earlier release declared.
    let mut tx = run.w.db.store.organization(run.w.org).await?;
    sqlx::query("INSERT INTO flags (org_id, key, owner_id) VALUES ($1, 'old.flag', $2)")
        .bind(run.w.org)
        .bind(ravi)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    run.fails("delete_flag", stale("old.flag", Value::Null))
        .await?;
    run.made("delete_flag", to("old.flag")).await?;

    // An alert on a saved query whose compute its user stopped: it does not start for a statement.
    let off = json!({"name": "off", "size": "XS"});
    run.made("create_compute", with("", off)).await?;
    run.made("start_compute", to("off")).await?;
    run.made("stop_compute", to("off")).await?;
    let mut document = query("SELECT 1");
    document["compute"] = json!("off");
    let body = json!({"name": "orders", "document": document});
    let orders = run.made("create_saved_query", with("", body)).await?;
    let document = json!({
        "version": 1, "title": "Too few orders", "saved_query": "orders",
        "condition": {"type": "any_rows"}, "every_minutes": 60
    });
    let body = json!({"name": "few", "document": document, "saved_query_version": 1});
    let few = run.made("create_alert", with("", body.clone())).await?;
    let few = text(&few, "id")?;
    run.fails_with(409, "create_alert", with("", body)).await?;
    let body = json!({"enabled": false});
    run.made("update_alert", with(&few, body.clone())).await?;
    run.fails_with(412, "update_alert", stale(&few, body))
        .await?;
    run.fails("evaluate_alert", to(&few)).await?;
    run.fails_with(412, "delete_alert", stale(&few, Value::Null))
        .await?;
    run.made("delete_alert", to(&few)).await?;
    run.made("delete_saved_query", to(&text(&orders, "id")?))
        .await?;

    jobs(&mut run).await?;

    // Last: a deleted workspace takes no other call, and a revoked session makes none.
    run.fails("delete_workspace", stale(&home, Value::Null))
        .await?;
    run.made("delete_workspace", to(&home)).await?;
    // Its old name was free, and another workspace took the one it would come back under.
    run.fails("restore_workspace", with(&home, json!({"name": "sales"})))
        .await?;
    run.made("restore_workspace", to(&home)).await?;
    let (_, credentials) = run
        .w
        .send(
            "GET",
            "/api/v1/me/credentials",
            Some(run.who),
            "",
            &Value::Null,
        )
        .await?;
    let password = credentials["items"]
        .as_array()
        .and_then(|all| all.iter().find(|c| c["kind"] == "password"))
        .ok_or_else(|| format!("no password: {credentials}"))?;
    let password = text(password, "id")?;
    // A password has no name.
    run.fails(
        "rename_my_credential",
        with(&password, json!({"name": "mine"})),
    )
    .await?;
    run.fails(
        "change_my_password",
        with(
            "",
            json!({"current": "not the password at all", "new": "another long enough password"}),
        ),
    )
    .await?;
    run.made(
        "change_my_password",
        with(
            "",
            json!({"current": "a long enough password", "new": "another long enough password"}),
        ),
    )
    .await?;
    run.made(
        "change_my_password",
        with(
            "",
            json!({"current": "another long enough password", "new": "a long enough password"}),
        ),
    )
    .await?;
    run.w.session().await?;
    let (_, listed) = run
        .w
        .send(
            "GET",
            "/api/v1/me/sessions",
            Some(run.who),
            "",
            &Value::Null,
        )
        .await?;
    let other = listed["items"]
        .as_array()
        .and_then(|all| all.iter().find(|s| s["current"] == false))
        .ok_or_else(|| format!("no other session: {listed}"))?;
    run.made("delete_my_session", to(&text(other, "id")?))
        .await?;
    // The password is the only way in the organization takes.
    run.fails("delete_my_credential", to(&password)).await?;
    run.made("revoke_my_sessions", to("")).await?;

    assert!(run.wrong.is_empty(), "{}", run.wrong.join("\n"));
    let without = |called: &BTreeSet<&'static str>| -> Vec<&str> {
        operations()
            .into_keys()
            .filter(|o| !called.contains(o) && !FILES.contains(o) && !CATALOG.contains(o))
            .collect()
    };
    assert_eq!(without(&run.allowed), WITHOUT_ALLOWED);
    assert_eq!(without(&run.failed), WITHOUT_FAILED);
    ends(&w).await?;
    w.stop().await
}

#[tokio::test]
async fn a_hidden_object_is_recorded_and_answers_as_one_that_is_not_there() -> TestResult {
    let mut w = World::new().await?;
    let admin = w.token(TokenScope::Write).await?;
    let computes = format!("/api/v1/w/{}/computes", WorkspaceId::from_uuid(w.ws));
    let etl = json!({"name": "etl", "size": "XS"});
    let (status, etl) = w
        .send("POST", &computes, Some(As::Token(&admin)), "", &etl)
        .await?;
    assert_eq!(status, 201, "{etl}");
    let (status, token) = {
        let cookie = w.session().await?;
        let body = json!({"name": "ci", "scope": "read"});
        w.send(
            "POST",
            "/api/v1/me/tokens",
            Some(As::Session(&cookie)),
            "",
            &body,
        )
        .await?
    };
    assert_eq!(status, 201, "{token}");
    w.new_records().await?;

    let (_, his) = w.ravi().await?;

    let ws = |id: Uuid| WorkspaceId::from_uuid(id).to_string();
    let (here, nowhere) = (ws(w.ws), ws(Uuid::now_v7()));
    let token = text(&token["token"], "id")?;
    let session = {
        let cookie = w.session().await?;
        let asha = Some(As::Session(&cookie));
        let (_, listed) = w
            .send("GET", "/api/v1/me/sessions", asha, "", &Value::Null)
            .await?;
        text(&listed["items"][0], "id")?
    };
    let cases = [
        (
            "DELETE",
            format!("/api/v1/w/{here}/computes/etl"),
            format!("/api/v1/w/{nowhere}/computes/etl"),
            ("compute.delete", text(&etl, "id")?),
        ),
        (
            "POST",
            format!("/api/v1/w/{here}/computes/ETL:stop"),
            format!("/api/v1/w/{nowhere}/computes/ETL:stop"),
            ("compute.stop", text(&etl, "id")?),
        ),
        (
            "DELETE",
            format!("/api/v1/me/tokens/{token}"),
            format!("/api/v1/me/tokens/{}", TokenId::from_uuid(Uuid::now_v7())),
            ("token.delete", token.clone()),
        ),
        (
            "DELETE",
            format!("/api/v1/me/sessions/{session}"),
            format!(
                "/api/v1/me/sessions/{}",
                SessionId::from_uuid(Uuid::now_v7())
            ),
            ("session.delete", session.clone()),
        ),
    ];
    let mut reader = w.db.connect_admin().await?;
    for (method, hidden, missing, (action, object)) in cases {
        let mut answers = Vec::new();
        for path in [&missing, &hidden] {
            let (status, mut body) = w
                .send(method, path, Some(As::Token(&his)), "", &Value::Null)
                .await?;
            body["error"]["support_id"] = Value::Null;
            answers.push((status, body));
            let left = w.of_the_call().await?;
            let expected = if path == &hidden {
                vec![(action.to_owned(), "denied".to_owned())]
            } else {
                Vec::new()
            };
            assert_eq!(left, expected, "{method} {path}");
        }
        assert_eq!(answers[0], answers[1], "{method} {hidden}");
        assert_eq!(answers[0].0, 404, "{method} {hidden}");
        let named: Option<String> = sqlx::query_scalar(
            "SELECT object_id FROM audit_records WHERE action = $1 AND outcome = 'denied' \
             UNION ALL SELECT object_id FROM org_audit_records WHERE action = $1 AND outcome = 'denied'",
        )
        .bind(action)
        .fetch_one(&mut reader)
        .await?;
        assert_eq!(named, Some(object));
    }
    w.stop().await
}

/// Each accept record of an action that starts an operation has one record of the operation's end, of the action the
/// registry names, and no other record names an operation's end.
async fn ends(w: &World) -> TestResult {
    let mut admin = w.db.connect_admin().await?;
    let end_of = |r: &Record| match audit_action(&r.action).map(|a| a.records) {
        Some(AuditRecords::AcceptAndEnd { end }) => end,
        _ => "",
    };
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let rows: Vec<Record> = sqlx::query_as(
                "SELECT id, action, outcome, reason_class, support_id, details ->> 'operation' AS operation \
                 FROM audit_records WHERE details ? 'operation' \
                 UNION ALL \
                 SELECT id, action, outcome, reason_class, support_id, details ->> 'operation' \
                 FROM org_audit_records WHERE details ? 'operation'",
            )
            .fetch_all(&mut admin)
            .await?;
            let (accepts, ends): (Vec<&Record>, Vec<&Record>) =
                rows.iter().partition(|r| r.support_id.is_some());
            let mut accepted: Vec<_> = accepts.iter().map(|r| (&r.operation, end_of(r))).collect();
            let mut ended: Vec<_> =
                ends.iter().map(|r| (&r.operation, r.action.as_str())).collect();
            accepted.sort_unstable();
            ended.sort_unstable();
            if accepted == ended && !accepted.is_empty() {
                return Ok::<_, Box<dyn Error>>(());
            }
            println!("accepted {accepted:?}\nended {ended:?}");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await?
}
