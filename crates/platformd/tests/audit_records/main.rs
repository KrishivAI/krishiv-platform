// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The records that every served operation which changes something leaves, read from the tables of a served platform:
//! an allowed call leaves as many as the registry says ([`AuditRecords`]), a refused call one `denied` and a failed
//! call one `failed`.
//!
//! Each area of the platform has a file here with the names of its operations, one test with their calls, on a server
//! of its own, and the operations with no request. Each is a list whose length is part of its type, so a longer list
//! is a visible change. A new operation changes the file of its area only: the area's test holds that each operation
//! it names has its calls, and `the_areas_together_are_the_registry` that no served operation is in no area.
//!
//! Not here: the sign-in routes, which have no caller yet (the identity crate's tests), and the modules `platformd
//! serve` does not mount yet.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_api::{Audit, Credential, RouteEntry};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::records::audit::{
    AuditRecord, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{
    AuditRecords, NoticeId, PersonId, PlatformId as _, SessionId, TokenId, WorkspaceId,
    audit_action,
};
use platformd::managed::StorageRoot;
use platformd::serve::{ServeConfig, ServeError, public_entries, start};
use platformd::settings_file::{JobSettings, MailSettings};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

mod access;
mod agents;
mod catalog;
mod computes;
mod cost;
mod dashboards;
mod git;
mod identity;
mod jobs;
mod notebooks;
mod organization;
mod pipelines;
mod platform;
mod projects;
mod records;
mod sandboxes;

type TestResult = Result<(), Box<dyn Error>>;

const CONSOLE_URL: &str = "https://console.krishiv.test";

/// The operations of one area. A new one is called by the area's test too, or named in one of its lists.
struct Area {
    name: &'static str,
    /// Its served operations that record and need a caller, sorted.
    operations: &'static [&'static str],
    /// Those with no allowed call here.
    without_allowed: &'static [&'static str],
    /// Those with no failing call here.
    without_failed: &'static [&'static str],
    /// Those with no call here at all: other tests hold their records.
    elsewhere: &'static [&'static [&'static str]],
}

const AREAS: &[Area] = &[
    access::AREA,
    agents::AREA,
    catalog::AREA,
    computes::AREA,
    cost::AREA,
    dashboards::AREA,
    identity::AREA,
    jobs::AREA,
    notebooks::AREA,
    organization::AREA,
    pipelines::AREA,
    platform::AREA,
    projects::AREA,
    records::AREA,
    sandboxes::AREA,
    git::AREA,
];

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

/// The denied records that one principal writes in a minute, over all objects; the next refusals are only counted.
const DENIED_A_MINUTE: usize = 100;

/// The served operations that record and need a caller, by their id.
fn operations() -> BTreeMap<&'static str, &'static RouteEntry> {
    public_entries()
        .into_iter()
        .filter(|e| !matches!(e.makes(), Audit::ReadNotRecorded))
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

/// A store for backups besides the install's own; `serve` only shows its name.
fn nas() -> platformd::backup::targets::Target {
    platformd::backup::targets::Target {
        url: "https://nas.invalid".to_owned(),
        bucket: "backups".to_owned(),
        region: "us-east-1".to_owned(),
        credentials_file: "/run/secrets/nas".to_owned(),
        same_machine: false,
    }
}

impl World {
    /// A notice of the person, by its wire id.
    async fn notice(&self) -> Result<String, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO notices (org_id, id, principal_id, kind, subject_kind, subject_id) \
             VALUES ($1, gen_random_uuid(), $2, 'credential.enrolled', 'credential', 'x') RETURNING id",
        )
        .bind(self.org)
        .bind(self.person)
        .fetch_one(&mut admin)
        .await?;
        Ok(NoticeId::from_uuid(id).to_string())
    }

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
            programs_tls: None,
            router: None,
            sandboxes: None,
            authority_dir: None,
            root_key: None,
            computes: None,
            storage_root: Some(StorageRoot::parse(&format!("file://{}", folder.display()))?),
            samples_dir: None,
            mcp_spool_dir: None,
            egress: Egress::default(),
            oidc_secrets: EnvOrFile::env_only(),
            admission: Admission::default(),
            backup: platformd::backup::targets::BackupSettings {
                targets: [("nas".to_owned(), nas())].into(),
                ..Default::default()
            },
            limits: RequestLimits::default(),
            jobs: JobSettings::default(),
            mail: MailSettings::default(),
            compute: Default::default(),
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

    /// The id of the first workspace, as a path names it.
    fn home(&self) -> String {
        WorkspaceId::from_uuid(self.ws).to_string()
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

    /// Nia, a member of the workspace with no role: her id and the text of a token of hers.
    async fn nia(&mut self) -> Result<(Uuid, String), Box<dyn Error>> {
        let nia = Uuid::now_v7();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, 'person', 'Nia', 'nia', 'nia@example.com', 'nia@example.com', 'active')",
        )
        .bind(self.org)
        .bind(nia)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(nia)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let asha = std::mem::replace(&mut self.person, nia);
        let hers = self.token(TokenScope::Write).await;
        self.person = asha;
        Ok((nia, hers?))
    }

    /// The text of a read-only token of `name`, one more admin of the organization and of the workspace. A refused
    /// change is refused by the token's scope, whoever holds it; more holders keep each one's refusals of a minute
    /// within [`DENIED_A_MINUTE`].
    async fn reader(&mut self, name: &str) -> Result<String, Box<dyn Error>> {
        let reader = Uuid::now_v7();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, 'person', $3, $3, $3 || '@example.com', $3 || '@example.com', 'active')",
        )
        .bind(self.org)
        .bind(reader)
        .bind(name)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $3)",
        )
        .bind(self.org)
        .bind(reader)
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
        .bind(reader)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'admin', $4)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(reader)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let asha = std::mem::replace(&mut self.person, reader);
        let text = self.token(TokenScope::Read).await;
        self.person = asha;
        text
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
    match entry.makes() {
        Audit::ReadNotRecorded => "",
        Audit::Action(action) | Audit::AuditedRead(action) => action,
    }
}

#[tokio::test]
async fn every_operation_refused_to_its_caller_leaves_one_denied_record() -> TestResult {
    let mut w = World::new().await?;
    // A token that may only read is refused every change but a statement, which it runs in a session that only reads
    // and may cancel; a statement and an audited read are refused to who has no role.
    let operations = operations();
    let mut readers = vec![w.token(TokenScope::Read).await?];
    while readers.len() * DENIED_A_MINUTE < operations.len() {
        let name = format!("reader{}", readers.len());
        readers.push(w.reader(&name).await?);
    }
    let (_, his) = w.ravi().await?;
    let mut wrong = Vec::new();
    for (n, (operation, entry)) in operations.into_iter().enumerate() {
        // A read token may read a file, so this caller is not refused it.
        if operation == "read_file" {
            continue;
        }
        let mut path = w.path(entry, "any");
        if let Some(asked) = entry.audited_query {
            path = format!("{path}?{}={}", asked.name, asked.values[0]);
        }
        // A workspace's trail is hidden from him with its workspace; the organization's is only refused.
        let (who, refused) = match entry.makes() {
            Audit::AuditedRead(_) if entry.path.contains("{ws}") => (&his, 404),
            Audit::AuditedRead(_) => (&his, 403),
            _ if ["run_statement", "cancel_statement"].contains(&operation) => (&his, 404),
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
    /// The caller's session, which makes the calls unless an area says otherwise.
    session: &'a str,
    /// A write token of the caller's.
    token: &'a str,
    allowed: BTreeSet<&'static str>,
    failed: BTreeSet<&'static str>,
    /// Whether a call started an operation, which ends with a record of its own.
    starts: bool,
    wrong: Vec<String>,
}

impl Run<'_> {
    /// Sends a call: its route, its path, the status and the body.
    async fn ask(
        &mut self,
        operation: &'static str,
        call: &Call<'_>,
    ) -> Result<(&'static RouteEntry, String, u16, Value), Box<dyn Error>> {
        let entry = *operations().get(operation).ok_or(operation)?;
        let path = self.w.path(entry, call.last);
        let method = entry.method.as_str();
        let (status, body) = self
            .w
            .send(method, &path, Some(self.who), call.extra, &call.body)
            .await?;
        let records = audit_action(action(entry)).map(|a| a.records);
        self.starts |= (200..300).contains(&status)
            && matches!(records, Some(AuditRecords::AcceptAndEnd { .. }));
        Ok((entry, path, status, body))
    }

    /// A call of another area's, made for what it leaves behind: that area's test holds its records.
    async fn given(&mut self, operation: &'static str, call: Call<'_>) -> TestResult {
        let (_, path, status, body) = self.ask(operation, &call).await?;
        if !(200..300).contains(&status) {
            return Err(format!("{operation} {path}: {status} {body}").into());
        }
        self.w.new_records().await?;
        Ok(())
    }

    async fn call(
        &mut self,
        operation: &'static str,
        call: Call<'_>,
        outcome: &str,
        answer: Option<u16>,
    ) -> Result<Value, Box<dyn Error>> {
        let (entry, path, status, body) = self.ask(operation, &call).await?;
        let mut left = self.w.of_the_call().await?;
        left.sort();
        let action = action(entry);
        let records = audit_action(action).ok_or(action)?.records;
        let good = match outcome {
            "allowed" => (200..300).contains(&status),
            _ => answer.map_or(status >= 400, |expected| status == expected),
        };
        let mut expected = match records {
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
        // An approval makes the grant too, which has the record every grant has.
        if operation == "approve_access_request" && outcome == "allowed" {
            expected.push(("grant.create".to_owned(), outcome.to_owned()));
        }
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

/// No operation is in no area, in two, or in one after its route is gone, and an area's lists name operations of its
/// own only. Needs no database.
#[test]
fn the_areas_together_are_the_registry() {
    for area in AREAS {
        assert!(area.operations.is_sorted(), "{}: not sorted", area.name);
        let lists = [area.without_allowed, area.without_failed];
        for operation in lists.iter().chain(area.elsewhere).copied().flatten() {
            assert!(
                area.operations.contains(operation),
                "{operation} is not of the area {}",
                area.name
            );
        }
    }
    let mut named: Vec<_> = AREAS.iter().flat_map(|a| a.operations).copied().collect();
    named.sort_unstable();
    assert_eq!(named, operations().into_keys().collect::<Vec<_>>());
}

/// Makes the calls of `area` on a server of its own, and holds that each of its operations left the records the
/// registry says, for an allowed call and for a failed one, or is in the area's list of those without.
///
/// A thread of its own with a big stack: the run starts the whole server in a debug build, and the frames of that
/// start-up outgrow a test thread's 2 MiB whenever the server gains a mount.
fn leaves_its_records(
    area: &'static Area,
    calls: impl AsyncFnOnce(&mut Run<'_>) -> TestResult + Send + 'static,
) -> TestResult {
    let run = std::thread::Builder::new()
        .name(area.name.to_owned())
        .stack_size(64 << 20)
        .spawn(move || -> Result<(), String> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            runtime
                .block_on(Box::pin(run_area(area, calls)))
                .map_err(|e| e.to_string())
        })?;
    run.join()
        .map_err(|_| "the run panicked")?
        .map_err(Into::into)
}

async fn run_area(area: &Area, calls: impl AsyncFnOnce(&mut Run<'_>) -> TestResult) -> TestResult {
    let mut w = World::new().await?;
    let session = w.session().await?;
    let token = w.token(TokenScope::Write).await?;
    let mut run = Run {
        w: &mut w,
        who: As::Session(&session),
        session: &session,
        token: &token,
        allowed: BTreeSet::new(),
        failed: BTreeSet::new(),
        starts: false,
        wrong: Vec::new(),
    };
    calls(&mut run).await?;

    assert!(run.wrong.is_empty(), "{}", run.wrong.join("\n"));
    let (allowed, failed, starts) = (run.allowed, run.failed, run.starts);
    for operation in allowed.union(&failed) {
        assert!(
            area.operations.contains(operation),
            "{operation} is not of the area {}",
            area.name
        );
        assert!(
            !area.elsewhere.iter().any(|all| all.contains(operation)),
            "{operation} has a call here, so it is not elsewhere"
        );
    }
    let without = |called: &BTreeSet<&'static str>| -> Vec<&str> {
        area.operations
            .iter()
            .copied()
            .filter(|o| !called.contains(o))
            .filter(|o| !area.elsewhere.iter().any(|all| all.contains(o)))
            .collect()
    };
    let sorted = |list: &[&'static str]| -> Vec<&str> {
        let mut all = list.to_vec();
        all.sort_unstable();
        all
    };
    assert_eq!(without(&allowed), sorted(area.without_allowed));
    assert_eq!(without(&failed), sorted(area.without_failed));
    ends(&w, starts).await?;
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
    // Who is in no workspace is refused before a name of the path is looked up: the record names the workspace.
    let cases = [
        (
            "DELETE",
            format!("/api/v1/w/{here}/computes/etl"),
            format!("/api/v1/w/{nowhere}/computes/etl"),
            ("compute.delete", here.clone()),
        ),
        (
            "POST",
            format!("/api/v1/w/{here}/computes/ETL:stop"),
            format!("/api/v1/w/{nowhere}/computes/ETL:stop"),
            ("compute.stop", here.clone()),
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
/// registry names, and no other record names an operation's end. There is at least one when a call `starts` one.
async fn ends(w: &World, starts: bool) -> TestResult {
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
            if accepted == ended && accepted.is_empty() != starts {
                return Ok::<_, Box<dyn Error>>(());
            }
            println!("accepted {accepted:?}\nended {ended:?}");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await?
}
