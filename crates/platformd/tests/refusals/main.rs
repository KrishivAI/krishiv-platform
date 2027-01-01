// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What each served operation answers a person who may not use it. One platform is started as `platformd serve` starts
//! it, so the access checker is the mounted one, and every entry of the public listener is called by a plain member
//! of the workspace, a viewer of it, and a person of the organization who is in no workspace. Each area has a file with
//! the expected status of its calls ([`Area::answers`]), what its paths name and what its calls send. An entry without a
//! line fails, so a new route comes with its refusals.
//!
//! Each call names things that exist and has a body the route accepts, and the admin sends the same one last. So a
//! member's 403 or 404 is a refusal, not a mistake in the request. An operator, who may make some things, walks alone and
//! is compared with the viewer ([`OPERATOR`]).
//!
//! Not here: what a session may do before its second factor and what a token's scope leaves out (`audit_records/`
//! and the crates' own tests).

mod access;
mod agents;
mod catalog;
mod computes;
mod cost;
mod dashboards;
mod git;
mod identity;
mod jobs;
mod names;
mod notebooks;
mod organization;
mod pipelines;
mod platform;
mod projects;
mod records;
mod sandboxes;

use std::collections::BTreeMap;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_api::{Credential, RouteEntry};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PersonId, PlatformId as _, WorkspaceId};
use platformd::serve::{ServeConfig, ServeError, public_entries, start};
use platformd::settings_file::{JobSettings, MailSettings};
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CONSOLE_URL: &str = "https://console.krishiv.test";

/// The operations of one area. A new operation gets its line in the file of its area.
struct Area {
    /// What each operation answers, by its id: a plain member of the workspace, a viewer of it, a person in no
    /// workspace, and the admin of both the workspace and the organization, whose status shows that the request itself
    /// was good. (An admin's 412 is the version the walk sends on purpose, so that nothing it still needs is changed or
    /// removed. Their 409 is the state of what the walk planted. Their 503 is the log store that this World does not
    /// have. A 400 or 404 for all four is a route of the caller's own: a passkey or a device request that was never
    /// begun, and a token that a console session does not have. The volume file routes are not mounted in this World,
    /// so their 404s are the router's own and prove nothing about access: their refusals, with an own-volume positive
    /// control, are in `isolation/` (`the_other_organizations_volume_files_are_absent`) and `audit_records/`. Nor are
    /// the routes of shared results, which need the same store: their refusals are in the catalog's `result_shares`.)
    answers: &'static [(&'static str, [u16; 4])],
    /// The lists that answer these callers (by their place in [`Area::answers`]) with nothing, and the admin with
    /// something.
    empty: &'static [(&'static str, &'static [usize])],
    /// The query a call of the area needs, if any.
    query: fn(&World, &str) -> Option<String>,
    /// The body of a call of the area, as the route accepts it, if it has one.
    body: fn(&World, &str) -> Option<Value>,
}

const AREAS: &[Area] = &[
    access::AREA,
    agents::AREA,
    catalog::AREA,
    computes::AREA,
    cost::AREA,
    dashboards::AREA,
    git::AREA,
    identity::AREA,
    jobs::AREA,
    notebooks::AREA,
    organization::AREA,
    pipelines::AREA,
    platform::AREA,
    projects::AREA,
    records::AREA,
    sandboxes::AREA,
];

/// What an operator of the workspace is answered where it is not a viewer's answer ([`Area::answers`]): what the role
/// gives on top. A route that is not here answers both alike, so one that opens to operators needs its line.
const OPERATOR: &[(&str, u16)] = &[
    ("create_branch", 201),
    ("create_catalog", 201),
    ("create_compute", 201),
    ("create_dashboard", 201),
    ("create_job", 201),
    ("create_saved_query", 201),
    ("install_samples", 202),
];

/// The served operations that need a caller, by their id.
fn operations() -> Result<BTreeMap<&'static str, &'static RouteEntry>, String> {
    let mut all = BTreeMap::new();
    for entry in public_entries() {
        if matches!(entry.credential, Credential::Public) {
            continue;
        }
        let doc = entry
            .doc
            .ok_or_else(|| format!("{} has no operation id", entry.path))?;
        if all.insert(doc.operation_id, entry).is_some() {
            return Err(format!("two operations are called {}", doc.operation_id));
        }
    }
    Ok(all)
}

/// A served platform with one workspace, its admin, and the things the calls name.
struct World {
    db: TestDb,
    org: Uuid,
    admin: Uuid,
    ws: Uuid,
    public: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), ServeError>>,
    calls: AtomicU32,
    /// The value of a path parameter, by `<operation id>.<parameter>` or, for every other operation, by `<parameter>`.
    named: BTreeMap<String, String>,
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
        let (org, admin) = (made.org_id, made.principal_id);
        let ws = made
            .workspace_id
            .ok_or("setup makes the default workspace")?;
        made.tx.commit().await?;
        let any: SocketAddr = "127.0.0.1:0".parse()?;
        let started = start(&ServeConfig {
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
            admission: Admission::default(),
            backup: platformd::backup::targets::BackupSettings {
                targets: [("nas".to_owned(), nas())].into(),
                ..Default::default()
            },
            limits: RequestLimits::default(),
            jobs: JobSettings::default(),
            mail: MailSettings::default(),
            compute: Default::default(),
            storage_root: None,
            samples_dir: None,
            mcp_spool_dir: None,
            egress: Egress::default(),
            oidc_secrets: EnvOrFile::env_only(),
        })
        .await?;
        let public = started.public_addr()?;
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(started.run(async move {
            let _ = stopped.await;
        }));
        Ok(Self {
            db,
            org,
            admin,
            ws,
            public,
            stop,
            task,
            calls: AtomicU32::new(0),
            named: BTreeMap::new(),
        })
    }

    async fn stop(self) -> TestResult {
        let _ = self.stop.send(());
        tokio::time::timeout(Duration::from_secs(30), self.task).await???;
        Ok(())
    }

    fn name(&mut self, key: &str, value: impl ToString) {
        self.named.insert(key.to_owned(), value.to_string());
    }

    /// One id, from a statement on the organization `$1`, the workspace `$2` and the admin `$3`.
    async fn plant(&self, sql: &str) -> Result<Uuid, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(self.org)
            .bind(self.ws)
            .bind(self.admin)
            .fetch_one(&mut admin)
            .await?)
    }

    /// A person of the organization, in no workspace.
    async fn person(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        self.plant(&format!(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             SELECT $1, gen_random_uuid(), 'person', '{name}', '{name}', '{name}@example.com', '{name}@example.com', \
                    'active' WHERE $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL RETURNING id"
        ))
        .await
    }

    /// A new member of the workspace, with `role` or none.
    async fn member(&self, name: &str, role: Option<&str>) -> Result<Uuid, Box<dyn Error>> {
        let id = self.person(name).await?;
        self.plant(&format!(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             VALUES ($1, $2, '{id}', $3) RETURNING principal_id"
        ))
        .await?;
        if let Some(role) = role {
            self.plant(&format!(
                "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
                 VALUES ($1, $2, '{id}', '{role}', $3) RETURNING principal_id"
            ))
            .await?;
        }
        Ok(id)
    }

    /// The text of a new full session of `principal`.
    async fn session(&self, principal: Uuid) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let origin = Origin {
            client: None,
            address: None,
        };
        let opened = session::open(&mut tx, self.org, principal, Stage::Full, &origin).await?;
        tx.commit().await?;
        Ok(opened.text.expose().to_owned())
    }

    /// The id of a new personal token of `principal`.
    async fn token(&self, principal: Uuid) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: principal,
                name: "walk",
                scope: TokenScope::Write,
                expiry: Expiry::Longest,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        tx.commit().await?;
        self.plant(&format!(
            "SELECT id FROM api_tokens WHERE org_id = $1 AND principal_id = '{principal}' \
             AND $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL"
        ))
        .await
    }

    /// One request in the session `who`: the status and the body.
    async fn send(
        &self,
        method: &str,
        path: &str,
        who: &str,
        extra: &str,
        body: &Value,
    ) -> Result<(u16, Value), Box<dyn Error>> {
        let call = self.calls.fetch_add(1, Ordering::Relaxed);
        let key = if method == "POST" {
            format!("Idempotency-Key: call-{call}\r\n")
        } else {
            String::new()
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
                     Content-Length: {}\r\nConnection: close\r\nCookie: {}={who}\r\n\
                     Origin: {CONSOLE_URL}\r\nX-Krishiv-Csrf: 1\r\n{key}{extra}\r\n{body}",
                    body.len(),
                    session::COOKIE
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

    /// What the admin makes with a call that must succeed.
    async fn make(&self, who: &str, path: &str, body: Value) -> Result<Value, Box<dyn Error>> {
        let path = path.replace("{ws}", &WorkspaceId::from_uuid(self.ws).to_string());
        let (status, made) = self
            .send("POST", &format!("/api/v1{path}"), who, "", &body)
            .await?;
        if !(200..300).contains(&status) {
            return Err(format!("POST {path}: {status} {made}").into());
        }
        Ok(made)
    }

    /// What each of `operations` answers the session `who`, called one after another.
    async fn walk(
        &self,
        who: &str,
        operations: &[(&'static str, &'static RouteEntry)],
    ) -> Result<Vec<(u16, Value)>, Box<dyn Error>> {
        let mut answers = Vec::with_capacity(operations.len());
        for (id, entry) in operations {
            let path = self.path(id, entry)? + &self.query(id);
            let method = entry.method.as_str();
            let answer = self
                .send(method, &path, who, "If-Match: \"99\"\r\n", &self.body(id))
                .await?;
            answers.push(answer);
        }
        Ok(answers)
    }

    /// The path of `entry` with everything it names.
    fn path(&self, operation: &str, entry: &RouteEntry) -> Result<String, Box<dyn Error>> {
        let mut out = String::new();
        let mut rest = entry.path;
        while let Some((before, after)) = rest.split_once('{') {
            let (name, tail) = after.split_once('}').ok_or("an open parameter")?;
            let value = self
                .named
                .get(&format!("{operation}.{name}"))
                .or_else(|| self.named.get(name))
                .ok_or_else(|| format!("{operation}: nothing to put for {{{name}}}"))?;
            out.push_str(before);
            out.push_str(value);
            rest = tail;
        }
        Ok(out + rest)
    }

    /// Makes one of everything the paths name, all of it the admin's: first what several areas name, then the areas'
    /// own. The order matters twice: the query history names the compute, and a `rule` is the organization's trust rule
    /// for the alert rules too, where it is a rule that is not there.
    async fn fill(&mut self, boss: &str, token: Uuid) -> TestResult {
        self.name("ws", WorkspaceId::from_uuid(self.ws));
        let person = PersonId::from_uuid(self.member("target", None).await?);
        self.name("person", person);
        self.name("principal", person);
        let other = PersonId::from_uuid(self.person("other").await?);
        self.name("other", other);
        catalog::fill(self, boss).await?;
        computes::fill(self, boss).await?;
        records::fill(self).await?;
        platform::fill(self).await?;
        cost::fill(self, boss).await?;
        access::fill(self).await?;
        dashboards::fill(self, boss).await?;
        jobs::fill(self, boss).await?;
        projects::fill(self).await?;
        notebooks::fill(self).await?;
        pipelines::fill(self).await?;
        organization::fill(self, boss).await?;
        agents::fill(self, boss).await?;
        sandboxes::fill(self).await?;
        git::fill(self).await?;
        identity::fill(self, token).await?;
        Ok(())
    }

    /// The query a call needs.
    fn query(&self, operation: &str) -> String {
        only_one(
            operation,
            AREAS
                .iter()
                .filter_map(|area| (area.query)(self, operation)),
        )
    }

    /// The body of a call, as the route accepts it.
    fn body(&self, operation: &str) -> Value {
        only_one(
            operation,
            AREAS.iter().filter_map(|area| (area.body)(self, operation)),
        )
    }
}

/// What one area gives `operation`, or the default. Two areas that each give something would hide one of them.
fn only_one<T: Default>(operation: &str, mut given: impl Iterator<Item = T>) -> T {
    let first = given.next();
    assert!(
        given.next().is_none(),
        "{operation}: a query or a body in two areas"
    );
    first.unwrap_or_default()
}

/// `operations` in the order of a walk: what removes things comes last, and what ends the caller's own session after
/// everything else.
fn in_order(
    operations: &BTreeMap<&'static str, &'static RouteEntry>,
) -> Vec<(&'static str, &'static RouteEntry)> {
    let mut all: Vec<_> = operations.iter().map(|(id, e)| (*id, *e)).collect();
    all.sort_by_key(|(id, e)| {
        // A tag is taken off its object while both are there, and a policy off its tag.
        let removes = (e.method.as_str() == "DELETE"
            && !["unassign_tag", "delete_tag_policy"].contains(id))
            || id.starts_with("purge");
        (*id == "revoke_my_sessions", removes, *id)
    });
    all
}

/// An operator walks a platform of its own, since its calls make things under the names the admin's would take.
#[tokio::test]
async fn an_operator_is_answered_as_a_viewer_but_for_what_its_role_gives() -> TestResult {
    let mut w = World::new().await?;
    let boss = w.session(w.admin).await?;
    let token = w.token(w.admin).await?;
    w.fill(&boss, token).await?;
    let operator = w.member("operator", Some("operator")).await?;
    let operator = w.session(operator).await?;
    let all = in_order(&operations()?);
    let answers = w.walk(&operator, &all).await?;
    w.stop().await?;

    let more: BTreeMap<&str, u16> = OPERATOR.iter().copied().collect();
    let viewers: BTreeMap<&str, u16> = AREAS
        .iter()
        .flat_map(|area| area.answers)
        .map(|(id, statuses)| (*id, statuses[1]))
        .collect();
    let mut wrong: Vec<String> = more
        .keys()
        .filter(|id| !viewers.contains_key(*id))
        .map(|id| format!("{id}: no such operation is served"))
        .collect();
    for ((id, _), (status, body)) in all.iter().zip(answers) {
        let want = more.get(id).or_else(|| viewers.get(id));
        if want != Some(&status) {
            wrong.push(format!("{id}: {status}, not {want:?}: {body}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

#[tokio::test]
async fn every_operation_refuses_those_who_may_not_use_it() -> TestResult {
    let mut w = World::new().await?;
    let boss = w.session(w.admin).await?;
    let token = w.token(w.admin).await?;
    w.fill(&boss, token).await?;
    let member = w.member("member", None).await?;
    let member = w.session(member).await?;
    let viewer = w.member("viewer", Some("viewer")).await?;
    let viewer = w.session(viewer).await?;
    let outsider = w.person("outsider").await?;
    let outsider = w.session(outsider).await?;
    // The whole organization is searched by an admin of the workspace only.
    let everyone = format!(
        "/api/v1/w/{}/principals?q=a&scope=organization",
        WorkspaceId::from_uuid(w.ws)
    );
    for (who, want) in [(&member, 403), (&viewer, 403), (&outsider, 404)] {
        let (status, answer) = w.send("GET", &everyone, who, "", &Value::Null).await?;
        assert_eq!(status, want, "{answer}");
    }
    let operations = operations()?;
    let all = in_order(&operations);
    // These three change nothing but what is their own, so they walk at the same time. The admin, who changes and
    // removes what the calls name, comes after them.
    let (member, viewer, outsider) = tokio::try_join!(
        w.walk(&member, &all),
        w.walk(&viewer, &all),
        w.walk(&outsider, &all),
    )?;
    let boss = w.walk(&boss, &all).await?;
    let mut answers: BTreeMap<&str, Vec<(u16, Value)>> = BTreeMap::new();
    for walked in [member, viewer, outsider, boss] {
        for ((id, _), answer) in all.iter().zip(walked) {
            answers.entry(id).or_default().push(answer);
        }
    }
    w.stop().await?;

    let listed = || AREAS.iter().flat_map(|area| area.answers.iter().copied());
    let expected: BTreeMap<&str, [u16; 4]> = listed().collect();
    assert_eq!(
        expected.len(),
        listed().count(),
        "an operation is listed twice"
    );
    let mut wrong = Vec::new();
    for (id, got) in &answers {
        let statuses: Vec<u16> = got.iter().map(|(status, _)| *status).collect();
        match expected.get(id) {
            Some(want) if statuses == want => {}
            want => wrong.push(format!(
                "{id}: {statuses:?}, not {want:?}; the admin's answer: {}",
                got[3].1
            )),
        }
    }
    for id in expected.keys().filter(|id| !answers.contains_key(*id)) {
        wrong.push(format!("{id}: no such operation is served"));
    }
    for (id, nothing_for) in AREAS.iter().flat_map(|area| area.empty) {
        for (caller, (status, body)) in answers[id].iter().enumerate() {
            // A list answers its entries as `items`; the Git copies, which are never paged, as `copies`.
            let nothing = ["items", "copies"]
                .iter()
                .any(|key| body[*key].as_array().is_some_and(Vec::is_empty));
            let expects_nothing = nothing_for.contains(&caller);
            if *status == 200 && nothing != expects_nothing && (expects_nothing || caller == 3) {
                wrong.push(format!("{id}: caller {caller} reads {body}"));
            }
        }
    }
    // Who manages nothing reads their own grants of an object, not those of others.
    for (caller, (_, body)) in answers["list_grants"].iter().enumerate() {
        if body.to_string().contains("\"target\"") != (caller == 3) {
            wrong.push(format!("list_grants: caller {caller} reads {body}"));
        }
    }
    for (caller, (status, body)) in answers["get_usage"].iter().enumerate() {
        let scope = if caller == 3 { "workspace" } else { "own" };
        if *status == 200 && body["scope"] != scope {
            wrong.push(format!("get_usage: caller {caller} reads {body}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}
