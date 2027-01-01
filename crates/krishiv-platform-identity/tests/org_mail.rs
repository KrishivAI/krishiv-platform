// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's mail server over HTTP (`/api/v1/org/mail`, `:test`) and the emails of an invitation and a reset:
//! who may set it, what a password is bound to and that it is never shown, the versions, the day's limit, that a reset
//! is emailed only when the admin gives the person's address, that a retried test sends nothing, that one organization
//! has nothing of another's, and that an email that is not sent changes nothing. The mail server is a local one that keeps every line; what the sender does
//! over TLS is tested in `krishiv-platform-mail`. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Request, StatusCode, header};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{
    ApiRouter, CSRF_HEADER, Caller, FrameConfig, Listener, RouteEntry, RouteTable,
};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::credential::passkey::Party;
use krishiv_platform_identity::org::{EmailReason, EmailResult};
use krishiv_platform_identity::org_mail::{
    OrgMailer, PasswordOf, PasswordSealer, SealFuture, SealUnavailable,
};
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope, org_mail_routes, people_routes, routes};
use krishiv_platform_mail::{Mail, Sender, Trust};
use krishiv_platform_outbound::{Dial, DialFuture, Resolve, ResolveFuture, Rules};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PersonId, PlatformId as _, Secret};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt;
use uuid::Uuid;
use zeroize::Zeroizing;

type TestResult = Result<(), Box<dyn Error>>;

const MAIL: &str = "/api/v1/org/mail";
const TEST: &str = "/api/v1/org/mail:test";
const PEOPLE: &str = "/api/v1/org/people";
const CONSOLE: &str = "https://krishiv.example.com";
const PASSWORD: &str = "mail-pass-word-1";

/// Lets these two through, whatever the database says of them, and refuses anyone else.
#[derive(Debug)]
struct AdminOnly([Uuid; 2]);

impl AccessCheck for AdminOnly {
    fn check<'a>(
        &'a self,
        caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move {
            if self.0.contains(&caller.principal_id) {
                Ok(())
            } else {
                Err(ApiError::new(ErrorCode::PermissionDenied, "Not an admin."))
            }
        })
    }
}

/// Every name is the private address the operator allows for `relay.corp` only.
#[derive(Debug)]
struct Names;

impl Resolve for Names {
    fn resolve<'a>(&'a self, _host: &'a str, port: u16) -> ResolveFuture<'a> {
        Box::pin(async move { Ok(vec![SocketAddr::from(([10, 0, 0, 8], port))]) })
    }
}

/// Reaches the local mail server whatever the judged address.
#[derive(Debug)]
struct Local(SocketAddr);

impl Dial for Local {
    fn dial(&self, _addr: SocketAddr) -> DialFuture<'_> {
        Box::pin(TcpStream::connect(self.0))
    }
}

/// Seals by writing the binding in front of the password, backwards.
#[derive(Debug)]
struct Seals;

fn binding(of: PasswordOf<'_>) -> Vec<u8> {
    format!("{}|{}|{}|{}|", of.org_id, of.host, of.port, of.username).into_bytes()
}

impl PasswordSealer for Seals {
    fn seal<'a>(&'a self, of: PasswordOf<'a>, password: &'a Secret) -> SealFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let mut sealed = binding(of);
            sealed.extend(password.expose().bytes().rev());
            Ok(sealed)
        })
    }

    fn open<'a>(
        &'a self,
        of: PasswordOf<'a>,
        sealed: &'a [u8],
    ) -> SealFuture<'a, Zeroizing<Vec<u8>>> {
        Box::pin(async move {
            sealed
                .strip_prefix(binding(of).as_slice())
                .map(|rest| Zeroizing::new(rest.iter().rev().copied().collect()))
                .ok_or_else(|| SealUnavailable(Cause::new("bound to something else")))
        })
    }
}

type Seen = Arc<Mutex<Vec<String>>>;

/// Talks to one client; every recipient at `refused.example` is refused, and one at `slow.example` gets no answer.
async fn talk(tcp: TcpStream, seen: Seen) -> io::Result<()> {
    let mut stream = BufReader::new(tcp);
    stream.write_all(b"220 mail.test\r\n").await?;
    let mut in_data = false;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let line = line.trim_end_matches(['\r', '\n']).to_owned();
        let reply = match line.as_str() {
            "." => "250 kept\r\n",
            _ if in_data => "",
            "DATA" => "354 write\r\n",
            "QUIT" => "221 bye\r\n",
            l if l.starts_with("RCPT") && l.contains("@slow.example") => "",
            l if l.starts_with("RCPT") && l.contains("@refused.example") => "550 secret words\r\n",
            _ => "250 fine\r\n",
        };
        in_data = (in_data || line == "DATA") && line != ".";
        seen.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line);
        if reply.is_empty() && !in_data {
            std::future::pending::<()>().await;
        }
        stream.write_all(reply.as_bytes()).await?;
    }
}

/// The mailer a world runs with.
#[derive(Debug, Clone, Copy)]
enum Mailer {
    Limit(u32),
    NoRootKey,
    Absent,
}

struct World {
    db: TestDb,
    sender: Sender,
    app: Router,
    org: Uuid,
    asha: Uuid,
    /// The admin of the second organization ([`World::second`]).
    other: Uuid,
    session: String,
    seen: Seen,
}

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    /// Whether it is the answer to a retry.
    replayed: bool,
    body: Value,
}

impl World {
    async fn new(mailer: Mailer) -> Result<Self, Box<dyn Error>> {
        Self::within(mailer, FrameConfig::default().deadline).await
    }

    /// As [`World::new`], with `deadline` for every request.
    async fn within(mailer: Mailer, deadline: Duration) -> Result<Self, Box<dyn Error>> {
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
        let (org, asha) = (made.org_id, made.principal_id);
        made.tx.commit().await?;
        let mut tx = db.store.organization(org).await?;
        let origin = Origin {
            client: Some("browser"),
            address: Some("192.0.2.7"),
        };
        let opened = session::open(&mut tx, org, asha, Stage::Full, &origin).await?;
        tx.commit().await?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let seen = Seen::default();
        let log = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                tokio::spawn(talk(tcp, Arc::clone(&log)));
            }
        });
        let mut rules = Rules::default();
        rules
            .egress
            .allow_private_hosts
            .push("relay.corp".to_owned());
        let sender = Sender::with_parts(
            rules,
            Arc::new(Names),
            Arc::new(Local(addr)),
            Trust::Public,
            Duration::from_secs(5),
        );
        let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0")
            .with_passkeys(Party::new("krishiv.example.com", CONSOLE, "Krishiv")?);
        let api = match mailer {
            Mailer::Limit(limit) => {
                api.with_mailer(OrgMailer::new(sender.clone(), Some(Arc::new(Seals)), limit))
            }
            Mailer::NoRootKey => api.with_mailer(OrgMailer::new(sender.clone(), None, 50)),
            Mailer::Absent => api,
        };
        let other = Uuid::new_v4();
        let mut entries = people_routes::entries();
        entries.extend(routes::entries());
        entries.extend(org_mail_routes::entries());
        let table = RouteTable::new(entries).map_err(|p| format!("the table is valid: {p:?}"))?;
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .access(Arc::new(AdminOnly([asha, other])))
            .idempotency(Idempotency::new(db.store.clone(), Arc::new(SystemClock)))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let router = routes::mount(people_routes::mount(router)?)?;
        let app = org_mail_routes::mount(router)?.finish(
            api,
            FrameConfig {
                allowed_origins: vec![HeaderValue::from_static(CONSOLE)],
                deadline,
                ..FrameConfig::default()
            },
        )?;
        let session = opened.text.expose().to_owned();
        Ok(Self {
            db,
            sender,
            app,
            org,
            asha,
            other,
            session,
            seen,
        })
    }

    /// One request; a `kses_` text is a console session, any other a bearer token.
    async fn call_as(
        &self,
        credential: &str,
        method: &str,
        uri: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let tag = if_match.map(|tag| (header::IF_MATCH, tag));
        self.send(credential, method, uri, tag, body).await
    }

    /// As [`World::call_as`], with any one header.
    async fn send(
        &self,
        credential: &str,
        method: &str,
        uri: &str,
        extra: Option<(HeaderName, &str)>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder().method(method).uri(uri);
        request = if credential.starts_with("kses_") {
            request
                .header(header::COOKIE, format!("{}={credential}", session::COOKIE))
                .header(header::ORIGIN, CONSOLE)
                .header(CSRF_HEADER, "1")
        } else if credential.is_empty() {
            request
        } else {
            request.header(header::AUTHORIZATION, format!("Bearer {credential}"))
        };
        if let Some((name, value)) = extra {
            request = request.header(name, value);
        }
        let body = match body {
            Some(v) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let status = response.status();
        let etag = response
            .headers()
            .get(header::ETAG)
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()?;
        let replayed = response.headers().contains_key("idempotency-replayed");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let text = String::from_utf8(bytes.to_vec())?;
        // Whatever a call answers, it holds neither the mail password nor the mail server's words.
        assert!(!text.contains(PASSWORD) && !text.contains("secret words"));
        let body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text)?
        };
        Ok(Answer {
            status,
            etag,
            replayed,
            body,
        })
    }

    /// One request of Asha's console session.
    async fn call(
        &self,
        method: &str,
        uri: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        self.call_as(&self.session, method, uri, if_match, body)
            .await
    }

    /// The admin's test email under an `Idempotency-Key`.
    async fn test_with(&self, key: &str) -> Result<Answer, Box<dyn Error>> {
        let key = (HeaderName::from_static("idempotency-key"), key);
        self.send(&self.session, "POST", TEST, Some(key), None)
            .await
    }

    /// Runs `sql` on the first organization's rows, with its id as `$1`.
    async fn sql(&self, sql: &'static str) -> TestResult {
        let mut tx = self.db.store.organization(self.org).await?;
        let done = sqlx::query(sql).bind(self.org).execute(&mut *tx).await?;
        assert!(done.rows_affected() > 0, "{sql}");
        tx.commit().await?;
        Ok(())
    }

    /// Makes a second organization with the admin `other`; their session.
    async fn second(&self) -> Result<String, Box<dyn Error>> {
        let org = Uuid::new_v4();
        let mut tx = self.db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'Beta', 'beta')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'Bea', 'bea', 'bea@beta.example.com', 'bea@beta.example.com')",
        )
        .bind(org)
        .bind(self.other)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) \
             VALUES ($1, $2, 'org_admin', $2)",
        )
        .bind(org)
        .bind(self.other)
        .execute(&mut *tx)
        .await?;
        let origin = Origin {
            client: Some("browser"),
            address: Some("192.0.2.8"),
        };
        let opened = session::open(&mut tx, org, self.other, Stage::Full, &origin).await?;
        tx.commit().await?;
        Ok(opened.text.expose().to_owned())
    }

    /// Makes [`World::other`] a second admin of the first organization; their session.
    async fn colleague(&self) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'Bea', 'bea', 'bea@example.com', 'bea@example.com')",
        )
        .bind(self.org)
        .bind(self.other)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) \
             VALUES ($1, $2, 'org_admin', $2)",
        )
        .bind(self.org)
        .bind(self.other)
        .execute(&mut *tx)
        .await?;
        let origin = Origin {
            client: Some("browser"),
            address: Some("192.0.2.8"),
        };
        let opened = session::open(&mut tx, self.org, self.other, Stage::Full, &origin).await?;
        tx.commit().await?;
        Ok(opened.text.expose().to_owned())
    }

    /// Locks the admin roles, before the requests that [`World::between`] waits for are sent.
    async fn roles_held(&self) -> Result<TenantTx, Box<dyn Error>> {
        let mut held = self.db.store.organization(self.org).await?;
        sqlx::query("SELECT 1 FROM org_role_bindings WHERE org_id = $1 FOR UPDATE")
            .bind(self.org)
            .execute(&mut *held)
            .await?;
        Ok(held)
    }

    /// Waits until `waiting` requests wait for the roles that `held` has, runs `change` and lets them go: the requests
    /// passed the access check before the change and look at the role and the session after it.
    async fn between(
        &self,
        mut held: TenantTx,
        waiting: i64,
        change: Option<&'static str>,
    ) -> TestResult {
        self.until(async |w: &World| {
            let sql = "SELECT count(*) FROM pg_stat_activity WHERE $1::uuid IS NOT NULL \
                       AND datname = current_database() AND wait_event_type = 'Lock'";
            Ok(w.number(sql).await? >= waiting)
        })
        .await?;
        if let Some(change) = change {
            sqlx::query(change)
                .bind(self.org)
                .execute(&mut *held)
                .await?;
        }
        held.commit().await?;
        Ok(())
    }

    /// The recipients the mail server was given.
    fn recipients(&self) -> Vec<String> {
        let seen = self.seen().into_iter();
        seen.filter(|line| line.starts_with("RCPT")).collect()
    }

    /// Waits until `ready` says so, at most 10 seconds.
    async fn until(
        &self,
        ready: impl AsyncFn(&Self) -> Result<bool, Box<dyn Error>>,
    ) -> TestResult {
        for _ in 0..500 {
            if ready(self).await? {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err("it did not happen in 10 seconds".into())
    }

    async fn put(&self, version: u32, body: Value) -> Result<Answer, Box<dyn Error>> {
        self.call("PUT", MAIL, Some(&format!("\"{version}\"")), Some(body))
            .await
    }

    async fn invite(&self, name: &str, host: &str) -> Result<Answer, Box<dyn Error>> {
        let body = json!({"name": name, "email": format!("{name}@{host}")});
        self.call("POST", PEOPLE, None, Some(body)).await
    }

    fn seen(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How many emails the server took.
    fn taken(&self) -> usize {
        self.seen().iter().filter(|line| *line == ".").count()
    }

    /// The whole audit trail as text.
    async fn audit(&self) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT row_to_json(a)::text FROM org_audit_records a WHERE org_id = $1",
        )
        .bind(self.org)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows.join("\n"))
    }

    /// Waits for the next UTC day when this one is about to end: the day's count starts again at midnight.
    async fn within_one_day(&self) -> TestResult {
        let mut tx = self.db.store.organization(self.org).await?;
        let left: f64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM (date_trunc('day', t) + interval '1 day' - t))::float8 \
             FROM (SELECT clock_timestamp() AT TIME ZONE 'UTC' AS t) now",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        if left < 20.0 {
            tokio::time::sleep(Duration::from_secs_f64(left + 0.1)).await;
        }
        Ok(())
    }

    /// The number that `sql` reads, with the first organization's id as `$1`.
    async fn number(&self, sql: &'static str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let n = sqlx::query_scalar(sql)
            .bind(self.org)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(n)
    }

    async fn count_of(&self) -> Result<i32, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let n = sqlx::query_scalar("SELECT day_count FROM org_mail WHERE org_id = $1")
            .bind(self.org)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(n)
    }
}

/// A server that asks for no password, at the operator's named host.
fn relay() -> Value {
    json!({
        "host": "relay.corp", "port": 25, "encryption": "none",
        "from_address": "krishiv@example.com", "from_name": "Krishiv",
    })
}

/// A server with a password.
fn signed() -> Value {
    json!({
        "host": "relay.corp", "port": 587, "encryption": "starttls",
        "username": "robot", "password": PASSWORD, "from_address": "krishiv@example.com",
    })
}

/// `body` with `key` set to `value`, or without it for `null`.
fn with(mut body: Value, key: &str, value: Value) -> Value {
    if let Some(object) = body.as_object_mut() {
        if value.is_null() {
            object.remove(key);
        } else {
            object.insert(key.to_owned(), value);
        }
    }
    body
}

/// The fields a `400` names.
fn fields(answer: &Answer) -> Vec<&str> {
    let found = answer.body.pointer("/error/details");
    found
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|f| f.get("field").and_then(Value::as_str))
        .collect()
}

fn email(answer: &Answer) -> Value {
    answer
        .body
        .pointer("/invitation/email")
        .or_else(|| answer.body.get("email"))
        .cloned()
        .unwrap_or_default()
}

#[tokio::test]
async fn an_invitation_and_a_reinvite_are_sent_with_their_link() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    assert_eq!(w.put(0, relay()).await?.status, StatusCode::OK);
    let added = w.invite("bo", "example.com").await?;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    assert_eq!(email(&added), json!({"outcome": "sent"}));
    let person = added.body["person"]["id"].as_str().unwrap_or_default();
    let again = w
        .call("POST", &format!("{PEOPLE}/{person}:reinvite"), None, None)
        .await?;
    assert_eq!(email(&again), json!({"outcome": "sent"}), "{}", again.body);
    let first = added.body["invitation"]["code"]
        .as_str()
        .unwrap_or_default();
    let second = again.body["code"].as_str().unwrap_or_default();
    assert!(first.starts_with("kinv_") && second.starts_with("kinv_"));

    let seen = w.seen().join("\n").replace("=\n", "");
    assert!(seen.contains("RCPT TO:<bo@example.com>"));
    assert!(seen.contains("Subject: Join Acme on Krishiv"));
    assert!(seen.contains("Asha Rao invites you to Acme"));
    for code in [first, second] {
        assert!(seen.contains(&format!("{CONSOLE}/invite/{code}")), "{seen}");
    }
    assert_eq!(w.taken(), 2);
    Ok(())
}

#[tokio::test]
async fn a_reset_is_emailed_only_to_the_address_the_admin_gives() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    w.put(0, relay()).await?;
    let added = w.invite("bo", "example.com").await?;
    let person = added.body["person"]["id"].as_str().unwrap_or_default();
    w.sql("UPDATE principals SET state = 'active' WHERE org_id = $1 AND name = 'bo'")
        .await?;
    w.sql(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
         SELECT org_id, gen_random_uuid(), id, 'password', 'x' FROM principals \
         WHERE org_id = $1 AND name = 'bo'",
    )
    .await?;
    for (verb, sent) in [("reset-second-step", 2), ("reset-credentials", 3)] {
        let uri = format!("{PEOPLE}/{person}:{verb}");
        let codes = "SELECT count(*) FROM invitations WHERE org_id = $1";
        let before = w.number(codes).await?;

        // Another address, and none at all, change nothing; `Bo@` can be someone else's mailbox than `bo@`.
        for wrong in ["bo@elsewhere.example", "Bo@example.com", ""] {
            let body = json!({ "email_to": wrong });
            let refused = w.call("POST", &uri, None, Some(body)).await?;
            assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
            assert_eq!(fields(&refused), ["email_to"]);
        }
        // An array is no request without an address, and neither is `null`.
        for body in [
            json!([]),
            json!(["bo@example.com"]),
            json!({ "email_to": null }),
        ] {
            let refused = w.call("POST", &uri, None, Some(body)).await?;
            assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        }
        assert_eq!(w.number(codes).await?, before);

        // Without the address the admin gets the link and nobody an email, with a body or without.
        for body in [None, Some(json!({}))] {
            let quiet = w.call("POST", &uri, None, body).await?;
            assert_eq!(quiet.status, StatusCode::OK, "{}", quiet.body);
            assert_eq!(email(&quiet), json!({"outcome": "not_requested"}));
            assert!(quiet.body["url"].is_string());
        }
        // Many clients send the header with no body.
        let json = (header::CONTENT_TYPE, "application/json");
        let empty = w.send(&w.session, "POST", &uri, Some(json), None).await?;
        assert_eq!(empty.status, StatusCode::OK, "{}", empty.body);
        assert_eq!(email(&empty), json!({"outcome": "not_requested"}));
        assert_eq!(w.taken(), sent - 1);

        let body = json!({"email_to": "bo@Example.com"});
        let asked = w.call("POST", &uri, None, Some(body)).await?;
        assert_eq!(email(&asked), json!({"outcome": "sent"}), "{}", asked.body);
        assert_eq!(w.taken(), sent);
        let code = asked.body["code"].as_str().unwrap_or_default();
        let seen = w.seen().join("\n").replace("=\n", "");
        assert!(seen.contains(&format!("{CONSOLE}/invite/{code}")), "{seen}");
    }
    assert_eq!(w.recipients(), ["RCPT TO:<bo@example.com>"; 3]);
    assert!(w.audit().await?.contains("requested"));
    Ok(())
}

#[tokio::test]
async fn a_retried_invitation_or_reset_keeps_the_first_link() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    w.put(0, relay()).await?;
    let added = w.invite("bo", "example.com").await?;
    let person = added.body["person"]["id"].as_str().unwrap_or_default();
    let to = json!({"email_to": "bo@example.com"});
    let cases = [
        ("reinvite", None, 1),
        ("reset-second-step", None, 0),
        ("reset-second-step", Some(to.clone()), 1),
        ("reset-credentials", Some(to), 1),
    ];
    for (at, (verb, body, emails)) in cases.into_iter().enumerate() {
        if at == 1 {
            w.sql("UPDATE principals SET state = 'active' WHERE org_id = $1 AND name = 'bo'")
                .await?;
            w.sql(
                "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
                 SELECT org_id, gen_random_uuid(), id, 'password', 'x' FROM principals \
                 WHERE org_id = $1 AND name = 'bo'",
            )
            .await?;
        }
        let uri = format!("{PEOPLE}/{person}:{verb}");
        let name = format!("key-{at}");
        let post = async || {
            let key = (HeaderName::from_static("idempotency-key"), name.as_str());
            w.send(&w.session, "POST", &uri, Some(key), body.clone())
                .await
        };
        let taken = w.taken();
        let first = post().await?;
        assert_eq!(first.status, StatusCode::OK, "{verb}: {}", first.body);
        assert!(!first.replayed);
        let again = post().await?;
        assert_eq!(again.status, StatusCode::CONFLICT, "{verb}: {}", again.body);
        assert!(again.replayed);
        assert_eq!(
            again.body.pointer("/error/class"),
            Some(&json!("KRISHIV_ANSWER_SHOWN_ONCE"))
        );
        assert_eq!(w.taken(), taken + emails, "{verb}");
        let code = first.body["code"].as_str().unwrap_or_default();
        let link = format!("/api/v1/auth/invitations/{code}");
        let page = w.call_as("", "GET", &link, None, None).await?;
        assert_eq!(page.status, StatusCode::OK, "{verb}: {}", page.body);
    }
    // No link is kept with a key.
    let kept = "SELECT count(*) FROM idempotency_keys WHERE org_id = $1";
    assert_eq!(w.number(kept).await?, 4);
    let bare = "SELECT count(*) FROM idempotency_keys WHERE org_id = $1 AND answer IS NULL AND state = 'done'";
    assert_eq!(w.number(bare).await?, 4);
    Ok(())
}

#[tokio::test]
async fn a_slow_change_and_a_slow_mail_server_still_answer_with_the_link() -> TestResult {
    // The change takes 2.5 seconds and the mail server would take 5 more: together more than the request has.
    let w = World::within(Mailer::Limit(50), Duration::from_secs(6)).await?;
    w.put(0, relay()).await?;
    let mut people = Vec::new();
    for name in ["bo", "cy"] {
        let added = w.invite(name, "example.com").await?;
        people.push(
            added.body["person"]["id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        );
    }
    let [bo, cy] = people.as_slice() else {
        return Err("two people".into());
    };
    w.sql(
        "UPDATE principals SET email = replace(lower(name), ' ', '.') || '@slow.example', \
         email_key = replace(lower(name), ' ', '.') || '@slow.example' WHERE org_id = $1",
    )
    .await?;
    w.sql("UPDATE principals SET state = 'active' WHERE org_id = $1 AND name = 'cy'")
        .await?;
    let reinvite = format!("{PEOPLE}/{bo}:reinvite");
    let reset = format!("{PEOPLE}/{cy}:reset-credentials");
    let to = json!({"email_to": "cy@slow.example"});
    let slowly = async |held| {
        tokio::time::sleep(Duration::from_millis(2500)).await;
        w.between(held, 2, None).await
    };
    // Two at a time: the test's store has four connections.
    let held = w.roles_held().await?;
    let (added, again, released) = tokio::join!(
        w.invite("di", "slow.example"),
        w.call("POST", &reinvite, None, None),
        slowly(held),
    );
    released?;
    let held = w.roles_held().await?;
    let (reset, test, released) = tokio::join!(
        w.call("POST", &reset, None, Some(to)),
        w.call("POST", TEST, None, None),
        slowly(held),
    );
    released?;
    let late = json!({"outcome": "failed", "reason": "timeout"});
    let (added, again, reset, test) = (added?, again?, reset?, test?);
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    assert_eq!(email(&added), late);
    assert!(added.body["invitation"]["url"].is_string());
    for answer in [&again, &reset] {
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert_eq!(email(answer), late);
        assert!(answer.body["url"].is_string());
    }
    assert_eq!((test.status, test.body), (StatusCode::OK, late));
    Ok(())
}

#[tokio::test]
async fn an_email_that_is_not_sent_leaves_the_invitation_and_its_link() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    w.put(0, relay()).await?;
    let refused = w.invite("bo", "refused.example").await?;
    assert_eq!(refused.status, StatusCode::CREATED);
    assert_eq!(
        email(&refused),
        json!({"outcome": "failed", "reason": "recipient_refused", "smtp_code": 550})
    );
    // A server that offers no STARTTLS gets neither the password nor the link.
    assert_eq!(w.put(1, signed()).await?.status, StatusCode::OK);
    let clear = w.invite("cy", "example.com").await?;
    assert_eq!(email(&clear), json!({"outcome": "failed", "reason": "tls"}));
    for answer in [&refused, &clear] {
        let code = answer.body["invitation"]["code"]
            .as_str()
            .unwrap_or_default();
        assert!(!w.seen().iter().any(|line| line.contains(code)));
        let page = w
            .call_as(
                "",
                "GET",
                &format!("/api/v1/auth/invitations/{code}"),
                None,
                None,
            )
            .await?;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    }
    assert_eq!(w.taken(), 0);
    Ok(())
}

#[tokio::test]
async fn without_a_mail_server_an_invitation_works_as_before() -> TestResult {
    for mailer in [Mailer::Limit(50), Mailer::NoRootKey, Mailer::Absent] {
        let w = World::new(mailer).await?;
        let added = w.invite("bo", "example.com").await?;
        assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
        assert_eq!(email(&added), json!({"outcome": "not_configured"}));
        assert_eq!(w.call("GET", MAIL, None, None).await?.status, 404);
        let test = w.call("POST", TEST, None, None).await?.status;
        assert!(test == 404 || matches!(mailer, Mailer::Absent) && test == 503);
        assert!(w.seen().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn the_password_is_stored_sealed_and_never_shown() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    let set = w.put(0, signed()).await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.etag.as_deref(), Some("\"1\""));
    let read = w.call("GET", MAIL, None, None).await?;
    assert_eq!(read.body, set.body);
    assert_eq!(read.body["has_password"], json!(true));
    assert!(read.body.get("password").is_none());
    let audit = w.audit().await?;
    assert!(audit.contains("org_mail.set") && audit.contains("robot"));
    assert!(!audit.contains(PASSWORD));
    let sealed: Vec<u8> = {
        let mut tx = w.db.store.organization(w.org).await?;
        let sealed = sqlx::query_scalar("SELECT password FROM org_mail WHERE org_id = $1")
            .bind(w.org)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        sealed
    };
    assert!(sealed.starts_with(format!("{}|relay.corp|587|robot|", w.org).as_bytes()));
    Ok(())
}

#[tokio::test]
async fn a_stored_password_is_kept_only_for_its_own_server_and_user() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    let kept = with(signed(), "password", Value::Null);
    let none_yet = w.put(0, kept.clone()).await?;
    assert_eq!(none_yet.status, StatusCode::BAD_REQUEST);
    assert_eq!(fields(&none_yet), ["password"], "{}", none_yet.body);
    w.put(0, signed()).await?;
    // Another spelling of the same host, and another sender's name: the password stays.
    let same = with(kept.clone(), "from_name", json!("Data"));
    let same = with(same, "host", json!("Relay.Corp."));
    let same = w.put(1, same).await?;
    assert_eq!(same.status, StatusCode::OK, "{}", same.body);
    assert_eq!(same.body["has_password"], json!(true));
    for (key, value) in [
        ("host", json!("mail.attacker.example")),
        ("port", json!(465)),
        ("username", json!("other")),
    ] {
        let moved = w.put(2, with(kept.clone(), key, value)).await?;
        assert_eq!(moved.status, StatusCode::BAD_REQUEST, "{key}");
        assert_eq!(fields(&moved), ["password"], "{key}: {}", moved.body);
    }
    let nameless = w.put(2, with(signed(), "username", Value::Null)).await?;
    assert_eq!(fields(&nameless), ["username"], "{}", nameless.body);
    assert_eq!(w.call("GET", MAIL, None, None).await?.body, same.body);
    Ok(())
}

#[tokio::test]
async fn a_server_that_is_not_accepted_names_its_field() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    for (body, field) in [
        (with(signed(), "port", json!(22)), "port"),
        (with(signed(), "encryption", json!("none")), "encryption"),
        (
            with(relay(), "host", json!("mail.example.com")),
            "encryption",
        ),
        (
            with(relay(), "from_address", json!("a@b.c\r\nBcc: x@y.z")),
            "from_address",
        ),
        (
            with(relay(), "from_name", json!("A\r\nBcc: x@y.z")),
            "from_name",
        ),
        (with(signed(), "host", json!("a b")), "host"),
        (with(signed(), "host", json!("[")), "host"),
    ] {
        let answer = w.put(0, body).await?;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{field}");
        assert_eq!(fields(&answer), [field], "{}", answer.body);
    }
    // `null` is no way to leave a sign-in out: the server would be used without one.
    for field in ["username", "password"] {
        let answer = w.put(0, with(signed(), field, Value::Null)).await?;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{field}");
    }
    assert_eq!(w.call("GET", MAIL, None, None).await?.status, 404);
    Ok(())
}

#[tokio::test]
async fn a_password_needs_a_root_key() -> TestResult {
    let w = World::new(Mailer::NoRootKey).await?;
    assert_eq!(w.put(0, signed()).await?.status, 503);
    assert_eq!(w.put(0, relay()).await?.status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn versions_and_the_days_count_outlive_a_deleted_server() -> TestResult {
    let w = World::new(Mailer::Limit(2)).await?;
    w.within_one_day().await?;
    assert_eq!(w.put(1, relay()).await?.status, 412);
    assert_eq!(w.put(0, relay()).await?.status, 200);
    assert_eq!(w.put(0, relay()).await?.status, 412);
    w.invite("bo", "example.com").await?;
    let delete = |tag| w.call("DELETE", MAIL, Some(tag), None);
    assert_eq!(delete("\"0\"").await?.status, 412);
    assert_eq!(delete("\"1\"").await?.status, 204);
    assert_eq!(delete("\"2\"").await?.status, 404);
    assert_eq!(w.call("GET", MAIL, None, None).await?.status, 404);
    // No version of the deleted server sets a new one; "0", no server, does, and versions do not repeat.
    assert_eq!(w.put(1, relay()).await?.status, 412);
    assert_eq!(w.put(2, relay()).await?.status, 412);
    assert_eq!(w.put(0, relay()).await?.etag.as_deref(), Some("\"3\""));

    assert_eq!(w.count_of().await?, 1);
    let second = w.invite("cy", "example.com").await?;
    assert_eq!(email(&second), json!({"outcome": "sent"}));
    let third = w.invite("di", "example.com").await?;
    assert_eq!(third.status, StatusCode::CREATED);
    assert_eq!(
        email(&third),
        json!({"outcome": "failed", "reason": "daily_limit"})
    );
    let test = w.call("POST", TEST, None, None).await?;
    assert_eq!(test.body["reason"], json!("daily_limit"));
    assert_eq!((w.taken(), w.count_of().await?), (2, 2));
    // Another day starts at 0.
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE org_mail SET count_day = count_day - 1 WHERE org_id = $1")
        .bind(w.org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let next = w.invite("ed", "example.com").await?;
    assert_eq!(email(&next), json!({"outcome": "sent"}));
    assert_eq!(w.count_of().await?, 1);
    Ok(())
}

#[tokio::test]
async fn emails_at_once_stay_within_the_days_limit() -> TestResult {
    let w = World::new(Mailer::Limit(2)).await?;
    w.within_one_day().await?;
    w.put(0, relay()).await?;
    let (a, b, c, d) = tokio::try_join!(
        w.invite("bo", "example.com"),
        w.invite("cy", "example.com"),
        w.invite("di", "example.com"),
        w.invite("ed", "example.com"),
    )?;
    let sent = [a, b, c, d]
        .iter()
        .filter(|answer| email(answer) == json!({"outcome": "sent"}))
        .count();
    assert_eq!((sent, w.taken(), w.count_of().await?), (2, 2, 2));
    Ok(())
}

#[tokio::test]
async fn alerts_leave_a_fifth_of_the_day_to_invitations() -> TestResult {
    let w = World::new(Mailer::Limit(5)).await?;
    w.within_one_day().await?;
    w.put(0, relay()).await?;
    let alerts = OrgMailer::new(w.sender.clone(), Some(Arc::new(Seals)), 5).for_alerts();
    let mail = Mail {
        to: "asha@example.com".to_owned(),
        subject: "Alert few_orders triggered".to_owned(),
        text: "The condition holds.\n".to_owned(),
        html: "<p>The condition holds.</p>\n".to_owned(),
    };
    for _ in 0..4 {
        let sent = alerts.send(&w.db.store, w.org, &mail).await;
        assert_eq!(sent, EmailResult::sent());
    }
    let fifth = alerts.send(&w.db.store, w.org, &mail).await;
    assert_eq!(fifth, EmailResult::failed(EmailReason::DailyLimit));
    let invited = w.invite("bo", "example.com").await?;
    assert_eq!(email(&invited), json!({"outcome": "sent"}));
    assert_eq!((w.taken(), w.count_of().await?), (5, 5));
    Ok(())
}

#[tokio::test]
async fn an_alerts_email_that_the_server_did_not_take_is_not_counted() -> TestResult {
    let w = World::new(Mailer::Limit(5)).await?;
    w.within_one_day().await?;
    let mail = Mail {
        to: "asha@example.com".to_owned(),
        subject: "Alert few_orders triggered".to_owned(),
        text: "The condition holds.\n".to_owned(),
        html: "<p>The condition holds.</p>\n".to_owned(),
    };
    let mailer = OrgMailer::new(w.sender.clone(), Some(Arc::new(Seals)), 5);
    // The server offers no TLS, so nothing is given to it.
    w.put(
        0,
        with(
            with(signed(), "username", Value::Null),
            "password",
            Value::Null,
        ),
    )
    .await?;
    for _ in 0..8 {
        let failed = mailer.for_alerts().send(&w.db.store, w.org, &mail).await;
        assert_eq!(failed, EmailResult::failed(EmailReason::Tls));
    }
    assert_eq!((w.taken(), w.count_of().await?), (0, 0));
    // Nor is one whose password does not open.
    w.put(1, signed()).await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE org_mail SET password = 'other'::bytea WHERE org_id = $1")
        .bind(w.org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let unread = mailer.for_alerts().send(&w.db.store, w.org, &mail).await;
    assert_eq!(unread, EmailResult::failed(EmailReason::SettingsUnreadable));
    assert_eq!(w.count_of().await?, 0);
    // What a person asks for is counted all the same: it bounds how often an admin may try a server.
    mailer.send(&w.db.store, w.org, &mail).await;
    assert_eq!(w.count_of().await?, 1);
    Ok(())
}

#[test]
fn a_reason_is_the_same_word_in_the_api_and_in_a_row() -> TestResult {
    for reason in [
        EmailReason::Unresolved,
        EmailReason::AddressRefused,
        EmailReason::Connect,
        EmailReason::Tls,
        EmailReason::SignIn,
        EmailReason::SenderRefused,
        EmailReason::RecipientRefused,
        EmailReason::MessageRefused,
        EmailReason::Timeout,
        EmailReason::DailyLimit,
        EmailReason::SettingsRefused,
        EmailReason::SettingsUnreadable,
        EmailReason::Protocol,
    ] {
        assert_eq!(serde_json::to_value(reason)?, json!(reason.as_str()));
    }
    Ok(())
}

#[tokio::test]
async fn a_refused_invitation_sends_nothing() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    w.put(0, relay()).await?;
    w.invite("bo", "example.com").await?;
    let again = w.invite("bo", "example.com").await?;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);
    assert_eq!((w.taken(), w.count_of().await?), (1, 1));
    Ok(())
}

#[tokio::test]
async fn a_test_goes_to_the_admins_own_address() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    w.put(0, relay()).await?;
    let sent = w.call("POST", TEST, None, None).await?;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.body);
    assert_eq!(sent.body, json!({"outcome": "sent"}));
    let to: Vec<_> = w
        .seen()
        .into_iter()
        .filter(|l| l.starts_with("RCPT"))
        .collect();
    assert_eq!(to, ["RCPT TO:<asha@example.com>"]);
    assert!(w.audit().await?.contains("org_mail.test"));
    Ok(())
}

#[tokio::test]
async fn a_retried_test_sends_no_second_email() -> TestResult {
    let w = World::new(Mailer::Limit(1)).await?;
    w.within_one_day().await?;
    w.put(0, relay()).await?;
    for _ in 0..2 {
        let answer = w.test_with("one").await?;
        assert_eq!(answer.body, json!({"outcome": "sent"}));
    }
    for _ in 0..2 {
        let answer = w.test_with("two").await?;
        assert_eq!(answer.body["reason"], json!("daily_limit"));
    }
    assert_eq!((w.taken(), w.count_of().await?), (1, 1));
    Ok(())
}

#[tokio::test]
async fn a_test_whose_client_goes_away_is_recorded_and_not_sent_again() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    w.within_one_day().await?;
    w.put(0, relay()).await?;
    w.sql(
        "UPDATE principals SET email = 'asha@slow.example' WHERE org_id = $1 AND name = 'Asha Rao'",
    )
    .await?;
    tokio::select! {
        answer = w.test_with("one") => {
            return Err(format!("it was answered: {}", answer?.body).into());
        }
        waited = w.until(async |w: &World| Ok(!w.recipients().is_empty())) => waited?,
    }
    // The request is dropped here, while the mail server still says nothing.
    assert!(w.audit().await?.contains("org_mail.test"));
    let again = w.test_with("one").await?;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(
        again.body,
        json!({"outcome": "failed", "reason": "timeout"})
    );
    assert_eq!((w.recipients().len(), w.count_of().await?), (1, 1));
    Ok(())
}

#[tokio::test]
async fn an_admin_whose_role_ended_after_the_access_check_changes_nothing() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    let added = w.invite("bo", "example.com").await?;
    let bo = added.body["person"]["id"].as_str().unwrap_or_default();
    w.put(0, relay()).await?;
    let read = "SELECT version FROM org_mail WHERE org_id = $1";
    let version = w.number(read).await?;
    // The access check of this router lets Asha through all the same.
    w.sql("DELETE FROM org_role_bindings WHERE org_id = $1")
        .await?;
    let moved = with(relay(), "from_address", json!("other@example.com"));
    let people = "SELECT count(*) + (SELECT count(*) FROM invitations WHERE org_id = $1) \
                  FROM principals WHERE org_id = $1";
    let before = w.number(people).await?;
    let person = |verb: &str| format!("{PEOPLE}/{bo}:{verb}");
    let (reinvite, reset, second) = (
        person("reinvite"),
        person("reset-credentials"),
        person("reset-second-step"),
    );
    for (method, uri, body) in [
        ("PUT", MAIL, Some(moved)),
        ("DELETE", MAIL, None),
        ("POST", TEST, None),
        (
            "POST",
            PEOPLE,
            Some(json!({"name": "Cy", "email": "cy@example.com"})),
        ),
        ("POST", &reinvite, None),
        ("POST", &reset, None),
        ("POST", &second, None),
    ] {
        let refused = w.call(method, uri, Some("\"1\""), body).await?;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{method} {uri}");
        assert_eq!(refused.body["error"]["code"], json!("permission_denied"));
    }
    assert_eq!(w.number(read).await?, version);
    assert_eq!(w.number(people).await?, before);
    assert_eq!((w.taken(), w.count_of().await?), (0, 0));
    Ok(())
}

#[tokio::test]
async fn an_admin_whose_session_ends_after_the_access_check_changes_nothing() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    w.put(0, relay()).await?;
    let added = w.invite("bo", "example.com").await?;
    let bo = added.body["person"]["id"].as_str().unwrap_or_default();
    let taken = w.taken();
    let rows = "SELECT (SELECT count(*) FROM principals WHERE org_id = $1) \
                + (SELECT count(*) FROM invitations WHERE org_id = $1) \
                + (SELECT version FROM org_mail WHERE org_id = $1)";
    let before = w.number(rows).await?;
    let origin = Origin {
        client: Some("browser"),
        address: Some("192.0.2.7"),
    };
    let person = |verb: &str| format!("{PEOPLE}/{bo}:{verb}");
    for (method, uri, body) in [
        ("PUT", MAIL.to_owned(), Some(relay())),
        ("DELETE", MAIL.to_owned(), None),
        ("POST", TEST.to_owned(), None),
        (
            "POST",
            PEOPLE.to_owned(),
            Some(json!({"name": "Cy", "email": "cy@example.com"})),
        ),
        ("POST", person("reinvite"), None),
        ("POST", person("reset-credentials"), None),
        ("POST", person("reset-second-step"), None),
    ] {
        let mut tx = w.db.store.organization(w.org).await?;
        let opened = session::open(&mut tx, w.org, w.asha, Stage::Full, &origin).await?;
        tx.commit().await?;
        let held = w.roles_held().await?;
        let (refused, changed) = tokio::join!(
            w.call_as(opened.text.expose(), method, &uri, Some("\"1\""), body),
            w.between(held, 1, Some("DELETE FROM sessions WHERE org_id = $1")),
        );
        changed?;
        let refused = refused?;
        assert_eq!(refused.status, 401, "{method} {uri}: {}", refused.body);
    }
    assert_eq!(w.number(rows).await?, before);
    assert_eq!(w.taken(), taken);
    Ok(())
}

#[tokio::test]
async fn of_two_admins_who_reset_each_other_at_once_one_does() -> TestResult {
    let w = World::new(Mailer::Absent).await?;
    let bea = w.colleague().await?;
    let reset = |id: Uuid| format!("{PEOPLE}/{}:reset-credentials", PersonId::from_uuid(id));
    let (hers, mine) = (reset(w.asha), reset(w.other));
    let held = w.roles_held().await?;
    let (one, two, released) = tokio::join!(
        w.call("POST", &mine, None, None),
        w.call_as(&bea, "POST", &hers, None, None),
        w.between(held, 2, None),
    );
    released?;
    let mut answers = [one?.status.as_u16(), two?.status.as_u16()];
    answers.sort_unstable();
    // The first reset ended the other admin's session.
    assert_eq!(answers, [200, 401]);
    Ok(())
}

#[tokio::test]
async fn a_new_invitation_of_a_person_who_was_deactivated_is_not_emailed() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    w.put(0, relay()).await?;
    let post = async |person: &str, verb: &str| {
        let body = (verb == "deactivate").then(|| json!({}));
        let done = w
            .call("POST", &format!("{PEOPLE}/{person}:{verb}"), None, body)
            .await?;
        assert_eq!(done.status, StatusCode::OK, "{verb}: {}", done.body);
        Ok::<_, Box<dyn Error>>(done)
    };
    // Bo accepted by password, which leaves no sign-in time, and was reset; Cy never accepted.
    let bo_active = "UPDATE principals SET state = 'active' WHERE org_id = $1 AND name = 'bo'";
    for name in ["bo", "cy"] {
        let added = w.invite(name, "example.com").await?;
        assert_eq!(email(&added), json!({"outcome": "sent"}));
        let person = added.body["person"]["id"].as_str().unwrap_or_default();
        // Never deactivated: a new invitation is emailed.
        let again = post(person, "reinvite").await?;
        assert_eq!(email(&again), json!({"outcome": "sent"}), "{name}");
        if name == "bo" {
            w.sql(bo_active).await?;
            post(person, "reset-credentials").await?;
        }
        // What a restore deletes, so no reset is left to tell by.
        w.sql("DELETE FROM invitations WHERE org_id = $1 AND used_at IS NULL")
            .await?;
        post(person, "deactivate").await?;
        let back = post(person, "reactivate").await?;
        assert_eq!(back.body["state"], json!("pending"));
        let taken = w.taken();
        // Every later one too, not only the first.
        for _ in 0..2 {
            let again = post(person, "reinvite").await?;
            assert_eq!(email(&again), json!({"outcome": "not_requested"}), "{name}");
            assert!(again.body["url"].is_string());
        }
        assert_eq!(w.taken(), taken);
    }
    Ok(())
}

/// The migration that adds `principals.was_deactivated`.
const WAS_DEACTIVATED: &str = include_str!(
    "../../krishiv-platform-store/migrations/20261230165010_principals_was_deactivated.sql"
);

#[tokio::test]
async fn the_migration_marks_who_was_or_may_have_been_deactivated() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    // The table as it was before.
    sqlx::raw_sql(
        "DROP FUNCTION principals_was_deactivated() CASCADE; \
         ALTER TABLE principals DROP COLUMN was_deactivated; \
         INSERT INTO organizations (id, name, name_key) VALUES (gen_random_uuid(), 'Acme', 'acme'); \
         INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state, version) \
         SELECT o.id, gen_random_uuid(), 'person', v.name, v.name, v.name, v.name, v.state, v.version \
         FROM organizations o, (VALUES ('back', 'pending', 3), ('invited', 'pending', 1), \
             ('left', 'deactivated', 2), ('works', 'active', 5)) AS v (name, state, version)",
    )
    .execute(&mut admin)
    .await?;
    sqlx::raw_sql(WAS_DEACTIVATED).execute(&mut admin).await?;
    let marked = "SELECT name FROM principals WHERE was_deactivated ORDER BY name";
    let names: Vec<String> = sqlx::query_scalar(marked).fetch_all(&mut admin).await?;
    assert_eq!(names, ["back", "left"]);
    // From here on every writer's deactivation marks the person, and a reactivation leaves the mark.
    for state in ["deactivated", "active"] {
        sqlx::query("UPDATE principals SET state = $1 WHERE name = 'works'")
            .bind(state)
            .execute(&mut admin)
            .await?;
    }
    let names: Vec<String> = sqlx::query_scalar(marked).fetch_all(&mut admin).await?;
    assert_eq!(names, ["back", "left", "works"]);
    let forced = "SELECT relforcerowsecurity FROM pg_class WHERE oid = 'principals'::regclass";
    assert!(
        sqlx::query_scalar::<_, bool>(forced)
            .fetch_one(&mut admin)
            .await?
    );
    Ok(())
}

#[tokio::test]
async fn an_email_goes_through_the_server_that_is_set_when_it_is_counted() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    w.put(0, relay()).await?;
    // Another admin's change of the server is under way: the email waits for it and uses what it sets.
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE org_mail SET from_address = 'new@example.com' WHERE org_id = $1")
        .bind(w.org)
        .execute(&mut *tx)
        .await?;
    let change = async {
        w.until(async |w: &World| {
            let waiting = "SELECT count(*) FROM pg_stat_activity WHERE $1::uuid IS NOT NULL \
                 AND datname = current_database() AND wait_event_type = 'Lock'";
            Ok(w.number(waiting).await? > 0)
        })
        .await?;
        tx.commit().await?;
        Ok(())
    };
    let (added, ()) = tokio::try_join!(w.invite("bo", "example.com"), change)?;
    assert_eq!(email(&added), json!({"outcome": "sent"}));
    let seen = w.seen().join("\n");
    assert!(seen.contains("MAIL FROM:<new@example.com>"), "{seen}");
    assert!(!seen.contains("krishiv@example.com"), "{seen}");
    Ok(())
}

#[tokio::test]
async fn an_organization_has_nothing_of_the_other_ones_server() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    let set = w.put(0, relay()).await?;
    let bea = w.second().await?;
    let call = |method, uri, tag, body| w.call_as(&bea, method, uri, tag, body);
    assert_eq!(call("GET", MAIL, None, None).await?.status, 404);
    assert_eq!(call("POST", TEST, None, None).await?.status, 404);
    // The first organization's version is no version here, so nothing is there to change or delete.
    let own = with(relay(), "from_address", json!("beta@example.com"));
    let taken = call("PUT", MAIL, Some("\"1\""), Some(own.clone())).await?;
    assert_eq!(taken.status, 412, "{}", taken.body);
    let gone = call("DELETE", MAIL, Some("\"1\""), None).await?;
    assert_eq!(gone.status, 404, "{}", gone.body);
    assert!(w.seen().is_empty());

    // Each has its own server, sends through it and counts for itself.
    let made = call("PUT", MAIL, Some("\"0\""), Some(own)).await?;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    let sent = call("POST", TEST, None, None).await?;
    assert_eq!(sent.body, json!({"outcome": "sent"}));
    assert_eq!(w.recipients(), ["RCPT TO:<bea@beta.example.com>"]);
    let seen = w.seen().join("\n");
    assert!(seen.contains("MAIL FROM:<beta@example.com>"), "{seen}");
    assert_eq!(w.count_of().await?, 0);
    let deleted = call("DELETE", MAIL, Some("\"1\""), None).await?;
    assert_eq!(deleted.status, 204, "{}", deleted.body);
    assert_eq!(w.call("GET", MAIL, None, None).await?.body, set.body);
    Ok(())
}

#[tokio::test]
async fn only_a_console_session_of_an_admin_changes_it() -> TestResult {
    let w = World::new(Mailer::Limit(50)).await?;
    w.put(0, relay()).await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let made = token::create(
        &mut tx,
        w.org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: w.asha,
            name: "script",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    tx.commit().await?;
    let token = made.text.expose();
    for (method, uri, body) in [
        ("PUT", MAIL, Some(relay())),
        ("DELETE", MAIL, None),
        ("POST", TEST, None),
    ] {
        let by_token = w
            .call_as(token, method, uri, Some("\"1\""), body.clone())
            .await?;
        assert_eq!(by_token.status, 403, "{method}: {}", by_token.body);
        let nobody = w.call_as("", method, uri, Some("\"1\""), body).await?;
        assert_eq!(nobody.status, 401, "{method}");
    }
    assert_eq!(w.call_as("", "GET", MAIL, None, None).await?.status, 401);
    assert_eq!(w.taken(), 0);
    // Not the answer that the same person's session got under the key either.
    assert_eq!(w.test_with("one").await?.status, StatusCode::OK);
    let key = (HeaderName::from_static("idempotency-key"), "one");
    let replayed = w.send(token, "POST", TEST, Some(key), None).await?;
    assert_eq!(replayed.status, 403, "{}", replayed.body);
    assert_eq!(
        replayed.body["error"]["class"],
        json!("KRISHIV_SESSION_REQUIRED")
    );
    assert_eq!(w.taken(), 1);
    // Nor does a token learn that the session's request made a link.
    let added = w.invite("bo", "example.com").await?;
    let person = added.body["person"]["id"].as_str().unwrap_or_default();
    for verb in ["reinvite", "reset-second-step", "reset-credentials"] {
        if verb == "reset-second-step" {
            w.sql("UPDATE principals SET state = 'active' WHERE org_id = $1 AND name = 'bo'")
                .await?;
            w.sql(
                "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
                 SELECT org_id, gen_random_uuid(), id, 'password', 'x' FROM principals \
                 WHERE org_id = $1 AND name = 'bo'",
            )
            .await?;
        }
        let uri = format!("{PEOPLE}/{person}:{verb}");
        let post = async |credential| {
            let key = (HeaderName::from_static("idempotency-key"), verb);
            w.send(credential, "POST", &uri, Some(key), None).await
        };
        let first = post(w.session.as_str()).await?;
        assert_eq!(first.status, StatusCode::OK, "{verb}: {}", first.body);
        let replayed = post(token).await?;
        assert_eq!(replayed.status, 403, "{verb}: {}", replayed.body);
        assert!(!replayed.replayed, "{verb}");
        assert_eq!(
            replayed.body["error"]["class"],
            json!("KRISHIV_SESSION_REQUIRED")
        );
    }
    // Every route that makes a link is refused before its key is looked up.
    for entry in people_routes::entries() {
        let makes_link = [
            "/org/people",
            ":reinvite",
            ":reset-second-step",
            ":reset-credentials",
        ]
        .iter()
        .any(|end| entry.path.ends_with(end));
        if entry.method == krishiv_platform_http::Method::Post && makes_link {
            assert!(entry.session_only, "{}", entry.path);
        }
    }
    let read = w.call("GET", MAIL, None, None).await?;
    assert_eq!(read.etag.as_deref(), Some("\"1\""));
    Ok(())
}
