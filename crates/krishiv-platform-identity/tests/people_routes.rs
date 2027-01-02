// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's people over HTTP and the invitation page's read (`/org/people` and
//! `/auth/invitations/{code}`; ID1-5): an add makes a `pending`
//! person and a `kinv` code the public read answers (masked address, inviter, methods, workspaces), the one-address
//! rule, a reinvite voids the earlier code and refuses a person who is not pending, one `404` for every code that
//! does not work (unknown, malformed, used, expired, person no longer pending), renames with `If-Match` and no record
//! for a no-op, and a `read` token's refusal; through the frame against a migrated database. The access decision
//! is a check that lets the organization's first person through. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::http::{HeaderValue, Request, StatusCode, header};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::{IDEMPOTENCY_KEY, IDEMPOTENCY_REPLAYED, Idempotency};
use krishiv_platform_api::{
    ApiRouter, CSRF_HEADER, Caller, FrameConfig, Listener, RouteEntry, RouteTable,
};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::credential::passkey::Party;
use krishiv_platform_identity::password_change::{ChangeError, change};
use krishiv_platform_identity::people_routes::{
    self, ADMINS_WOULD_LOSE_ACCESS, DEACTIVATE_SELF, LAST_ADMIN, PERSON_EMAIL_TAKEN,
    PERSON_NOT_ACTIVE, PERSON_NOT_PENDING, REASSIGN_INACTIVE, REASSIGN_KIND, REASSIGN_NOT_MEMBER,
    REASSIGN_SELF, REASSIGN_UNKNOWN, RESET_NO_PASSWORD, RESET_OIDC_ONLY, RESET_SELF,
};
use krishiv_platform_identity::routes;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::throttle::{Limit, SignInLimits};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_identity::{own, passkey_routes};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::owned::OwnedKind;
use krishiv_platform_store::ways_in;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{
    ApiError, CatalogId, ErrorCode, PersonId, PlatformId as _, TeamId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const BASE: &str = "/api/v1/org/people";

const INVITATIONS: &str = "/api/v1/auth/invitations";

const CONSOLE: &str = "https://krishiv.example.com";

/// The owned kind these tests register: the catalog's `catalogs`, as `krishiv-platform-catalog` registers it.
const CATALOGS: OwnedKind = OwnedKind {
    table: "catalogs",
    kind: "'catalog'",
    owner: "owner_id",
    touch: "version = version + 1, updated_at = now()",
    live: "deleted_at IS NULL",
};

/// Lets `admin` through and refuses anyone else, but for a person's own credentials.
#[derive(Debug)]
struct AdminOnly(Uuid);

impl AccessCheck for AdminOnly {
    fn check<'a>(
        &'a self,
        caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move {
            if caller.principal_id == self.0 || entry.path.starts_with("/api/v1/me/") {
                Ok(())
            } else {
                Err(ApiError::new(ErrorCode::PermissionDenied, "Not an admin."))
            }
        })
    }
}

struct World {
    db: TestDb,
    app: Router,
    org: Uuid,
    asha: Uuid,
}

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    location: Option<String>,
    replayed: bool,
    /// The first `Set-Cookie`.
    cookie: Option<String>,
    body: Value,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        Self::limited(SignInLimits::default()).await
    }

    /// [`Self::new`] with the sign-in routes' `limits`.
    async fn limited(limits: SignInLimits) -> Result<Self, Box<dyn Error>> {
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

        let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0")
            .with_owned_kinds([CATALOGS])
            .with_passkeys(Party::new("krishiv.example.com", CONSOLE, "Krishiv")?)
            .with_limits(limits);
        let mut entries = people_routes::entries();
        entries.extend(routes::entries());
        entries.extend(own::entries());
        entries.extend(passkey_routes::entries());
        let table = RouteTable::new(entries).map_err(|p| format!("the table is valid: {p:?}"))?;
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .idempotency(Idempotency::new(db.store.clone(), clock))
            .access(Arc::new(AdminOnly(asha)))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let router = routes::mount(people_routes::mount(router)?)?;
        let app = passkey_routes::mount(own::mount(router)?)?.finish(
            api,
            FrameConfig {
                allowed_origins: vec![HeaderValue::from_static(CONSOLE)],
                ..FrameConfig::default()
            },
        )?;
        Ok(Self { db, app, org, asha })
    }

    /// A token of `principal` of `kind` with `scope`; its text.
    async fn token_of(
        &self,
        principal: Uuid,
        kind: TokenKind,
        scope: TokenScope,
    ) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind,
                principal_id: principal,
                name: "script",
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

    /// A full console session of Asha's; its cookie text. An add, a reinvite and a reset take only a session.
    async fn session(&self) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let origin = Origin {
            client: Some("browser"),
            address: Some("192.0.2.7"),
        };
        let opened = session::open(&mut tx, self.org, self.asha, Stage::Full, &origin).await?;
        tx.commit().await?;
        let text = opened.text.expose().to_owned();
        assert!(text.starts_with("kses_"), "a session's text form");
        Ok(text)
    }

    /// A token of Asha's with `scope`.
    async fn token(&self, scope: TokenScope) -> Result<String, Box<dyn Error>> {
        self.token_of(self.asha, TokenKind::Personal, scope).await
    }

    /// A live workspace of the organization; its id.
    async fn workspace(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let ws = Uuid::new_v4();
        let label = format!("l{}", ws.simple());
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('eu-1', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $4, 'eu-1')",
        )
        .bind(self.org)
        .bind(ws)
        .bind(name)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ws)
    }

    /// Runs `sql` with `binds` in a transaction of the workspace `ws` (`None`: of the organization).
    async fn exec(&self, ws: Option<Uuid>, sql: &'static str, binds: &[Uuid]) -> TestResult {
        let mut tx = match ws {
            Some(ws) => self.db.store.workspace(self.org, ws).await?,
            None => self.db.store.organization(self.org).await?,
        };
        let mut query = sqlx::query(sql);
        for b in binds {
            query = query.bind(*b);
        }
        query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The count `sql` (binds `org`, `principal`) answers in the workspace `ws` (`None`: the organization).
    async fn count(
        &self,
        ws: Option<Uuid>,
        sql: &'static str,
        principal: Uuid,
    ) -> Result<i64, Box<dyn Error>> {
        let mut tx = match ws {
            Some(ws) => self.db.store.workspace(self.org, ws).await?,
            None => self.db.store.organization(self.org).await?,
        };
        let (n,): (i64,) = sqlx::query_as(sql)
            .bind(self.org)
            .bind(principal)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(n)
    }

    async fn call(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        self.keyed(token, method, uri, if_match, None, body).await
    }

    /// [`Self::call`] with an `Idempotency-Key`.
    async fn keyed(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        if_match: Option<&str>,
        key: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder().method(method).uri(uri);
        // A session's text goes in the cookie, as the console sends it; any other text is a bearer token.
        request = if token.is_empty() {
            request
        } else if token.starts_with("kses_") {
            request
                .header(header::COOKIE, format!("{}={token}", session::COOKIE))
                .header(header::ORIGIN, CONSOLE)
                .header(CSRF_HEADER, "1")
        } else {
            request.header(header::AUTHORIZATION, format!("Bearer {token}"))
        };
        if let Some(tag) = if_match {
            request = request.header(header::IF_MATCH, tag);
        }
        if let Some(key) = key {
            request = request.header(IDEMPOTENCY_KEY, key);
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
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()?;
        let replayed = response
            .headers()
            .get(IDEMPOTENCY_REPLAYED)
            .is_some_and(|v| v.as_bytes() == b"true");
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()?;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answer {
            status,
            etag,
            location,
            replayed,
            cookie,
            body,
        })
    }

    /// `(object_id, object_name)` of the organization's audit records of changes made with `action`,
    /// oldest first.
    async fn records(
        &self,
        action: &str,
    ) -> Result<Vec<(Option<String>, Option<String>)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as(
            "SELECT object_id, object_name FROM org_audit_records \
             WHERE action = $1 AND outcome = 'allowed' ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// How many records with `action` say that the change failed.
    async fn failed(&self, action: &str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let n = sqlx::query_scalar(
            "SELECT count(*) FROM org_audit_records WHERE action = $1 AND outcome = 'failed'",
        )
        .bind(action)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(n)
    }
}

fn class(body: &Value) -> Option<&str> {
    body.pointer("/error/class").and_then(Value::as_str)
}

/// `POST /api/v1/org/people` of `name` and `email` by `token`.
async fn add(w: &World, token: &str, name: &str, email: &str) -> Result<Answer, Box<dyn Error>> {
    w.call(
        token,
        "POST",
        BASE,
        None,
        Some(json!({"name": name, "email": email})),
    )
    .await
}

/// The text at `pointer` in `body`.
fn text<'b>(body: &'b Value, pointer: &str) -> Result<&'b str, Box<dyn Error>> {
    body.pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("no text at {pointer} in {body}").into())
}

/// The public read of `code`.
async fn read(w: &World, code: &str) -> Result<Answer, Box<dyn Error>> {
    w.call("", "GET", &format!("{INVITATIONS}/{code}"), None, None)
        .await
}

#[tokio::test]
async fn an_add_makes_a_pending_person_and_a_code_the_page_reads() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let added = add(&w, &write, "  Bo Li ", "Bo@Example.com").await?;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let id = text(&added.body, "/person/id")?.to_owned();
    assert!(id.parse::<PersonId>().is_ok());
    assert_eq!(
        added.location.as_deref(),
        Some(format!("{BASE}/{id}").as_str())
    );
    assert_eq!(added.etag.as_deref(), Some("\"1\""));
    assert_eq!(text(&added.body, "/person/name")?, "Bo Li");
    assert_eq!(text(&added.body, "/person/state")?, "pending");
    assert_eq!(
        added.body.pointer("/person/needs_reset"),
        Some(&json!(false))
    );
    let code = text(&added.body, "/invitation/code")?.to_owned();
    assert!(code.starts_with("kinv_"), "{code}");
    assert_eq!(
        text(&added.body, "/invitation/url")?,
        format!("https://krishiv.example.com/invite/{code}")
    );
    assert!(text(&added.body, "/invitation/expires_at")?.ends_with('Z'));

    let page = read(&w, &code).await?;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert_eq!(text(&page.body, "/purpose")?, "invite");
    assert_eq!(text(&page.body, "/organization")?, "Acme");
    assert_eq!(text(&page.body, "/inviter")?, "Asha Rao");
    assert_eq!(text(&page.body, "/email")?, "B***@Example.com");
    assert_eq!(
        text(&page.body, "/expires_at")?,
        text(&added.body, "/invitation/expires_at")?
    );
    assert_eq!(page.body.pointer("/methods/password"), Some(&json!(true)));
    assert_eq!(page.body.pointer("/workspaces"), Some(&json!([])));
    // The code is stored hashed only.
    let stored = w
        .count(
            None,
            "SELECT count(*) FROM invitations WHERE org_id = $1 AND principal_id = $2 AND kind = 'invite' \
             AND used_at IS NULL AND expires_at > now() + interval '6 days 23 hours'",
            id.parse::<PersonId>()?.as_uuid(),
        )
        .await?;
    assert_eq!(stored, 1);
    assert_eq!(
        w.records("person.add").await?,
        vec![(Some(id.clone()), Some("Bo Li".to_owned()))]
    );

    // The person reads back pending, in the list and alone.
    let one = w
        .call(&write, "GET", &format!("{BASE}/{id}"), None, None)
        .await?;
    assert_eq!(one.status, StatusCode::OK);
    assert_eq!(text(&one.body, "/state")?, "pending");
    let listed = w.call(&write, "GET", BASE, None, None).await?;
    let names: Vec<&str> = listed.body["items"]
        .as_array()
        .ok_or("items")?
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(names, ["Asha Rao", "Bo Li"]);
    Ok(())
}

/// The public read of `code` from the client address `peer`: status, `Retry-After`, body.
async fn read_from(
    w: &World,
    code: &str,
    peer: &str,
) -> Result<(StatusCode, Option<String>, Value), Box<dyn Error>> {
    let request = Request::builder()
        .method("GET")
        .uri(format!("{INVITATIONS}/{code}"))
        .extension(ConnectInfo(peer.parse::<SocketAddr>()?))
        .body(Body::empty())?;
    let response = w.app.clone().oneshot(request).await?;
    let status = response.status();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().map(str::to_owned))
        .transpose()?;
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, retry_after, body))
}

/// The page is limited per client address before the code is looked up: past the limit a live code and an unknown
/// one get the same `429`, another address keeps its own count.
#[tokio::test]
async fn the_page_is_limited_per_client_address_before_the_lookup() -> TestResult {
    let window = Duration::from_secs(600);
    let w = World::limited(SignInLimits::new(
        Limit { tries: 3, window },
        Limit { tries: 100, window },
    ))
    .await?;
    let write = w.session().await?;
    let added = add(&w, &write, "Bo Li", "bo@example.com").await?;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let code = text(&added.body, "/invitation/code")?.to_owned();

    let (a, b) = ("192.0.2.7:40000", "192.0.2.8:40000");
    for _ in 0..2 {
        let (status, _, body) = read_from(&w, &code, a).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, _, _) = read_from(&w, "kinv_unknown", a).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The fourth read from `a` is refused, the live code as the unknown one, alike.
    let (live, wait, live_body) = read_from(&w, &code, a).await?;
    assert_eq!(live, StatusCode::TOO_MANY_REQUESTS, "{live_body}");
    let wait: u64 = wait.as_deref().ok_or("no Retry-After")?.parse()?;
    assert!((1..=600).contains(&wait), "{wait}");
    assert_eq!(
        live_body.pointer("/error/details/reason"),
        Some(&json!("peer_address"))
    );
    let (unknown, _, unknown_body) = read_from(&w, "kinv_unknown", a).await?;
    assert_eq!(unknown, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        unknown_body.pointer("/error/class"),
        live_body.pointer("/error/class")
    );
    assert_eq!(
        unknown_body.pointer("/error/details"),
        live_body.pointer("/error/details")
    );

    // Another address has its own count.
    let (status, _, body) = read_from(&w, &code, b).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

#[tokio::test]
async fn the_page_shows_the_workspaces_an_admin_added_the_person_to() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let added = add(&w, &write, "Bo", "bo@example.com").await?;
    let bo = text(&added.body, "/person/id")?
        .parse::<PersonId>()?
        .as_uuid();
    let ws = w.workspace("Sales").await?;
    w.exec(
        Some(ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
        &[w.org, ws, bo, w.asha],
    )
    .await?;
    let page = read(&w, text(&added.body, "/invitation/code")?).await?;
    assert_eq!(
        page.body.pointer("/workspaces"),
        Some(&json!([{"name": "Sales", "role": "member"}]))
    );
    Ok(())
}

#[tokio::test]
async fn one_address_is_one_live_persons() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    // Asha's own address, in another case and with spaces.
    let taken = add(&w, &write, "Other", " ASHA@example.com ").await?;
    assert_eq!(taken.status, StatusCode::CONFLICT);
    assert_eq!(class(&taken.body), Some(PERSON_EMAIL_TAKEN));
    // A retried add under one key is no replay of a code: the second is the same `409`.
    let first = w
        .keyed(
            &write,
            "POST",
            BASE,
            None,
            Some("k-1"),
            Some(json!({"name": "Bo", "email": "bo@example.com"})),
        )
        .await?;
    assert_eq!(first.status, StatusCode::CREATED);
    let again = w
        .keyed(
            &write,
            "POST",
            BASE,
            None,
            Some("k-1"),
            Some(json!({"name": "Bo", "email": "bo@example.com"})),
        )
        .await?;
    assert!(!again.replayed);
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(class(&again.body), Some(PERSON_EMAIL_TAKEN));
    // A deactivated person's address is free again.
    let bo = text(&first.body, "/person/id")?
        .parse::<PersonId>()?
        .as_uuid();
    w.exec(
        None,
        "UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND id = $2",
        &[w.org, bo],
    )
    .await?;
    let reused = add(&w, &write, "Bo Two", "bo@example.com").await?;
    assert_eq!(reused.status, StatusCode::CREATED, "{}", reused.body);
    for (name, email, field) in [
        ("", "x@example.com", "name"),
        ("X", "no-at", "email"),
        ("X", "a b@example.com", "email"),
        ("X", "@example.com", "email"),
    ] {
        let refused = add(&w, &write, name, email).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{email}");
        assert_eq!(
            refused
                .body
                .pointer("/error/details/0/field")
                .and_then(Value::as_str),
            Some(field)
        );
    }
    assert_eq!(w.records("person.add").await?.len(), 2);
    assert_eq!(w.failed("person.add").await?, 6);
    Ok(())
}

#[tokio::test]
async fn a_reinvite_voids_the_earlier_code_and_takes_only_a_pending_person() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let added = add(&w, &write, "Bo", "bo@example.com").await?;
    let id = text(&added.body, "/person/id")?.to_owned();
    let first = text(&added.body, "/invitation/code")?.to_owned();
    let again = w
        .call(&write, "POST", &format!("{BASE}/{id}:reinvite"), None, None)
        .await?;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    let second = text(&again.body, "/code")?.to_owned();
    assert_ne!(first, second);
    assert_eq!(read(&w, &first).await?.status, StatusCode::NOT_FOUND);
    assert_eq!(read(&w, &second).await?.status, StatusCode::OK);
    assert_eq!(
        w.records("person.reinvite").await?,
        vec![(Some(id.clone()), Some("Bo".to_owned()))]
    );

    let asha = PersonId::from_uuid(w.asha);
    let active = w
        .call(
            &write,
            "POST",
            &format!("{BASE}/{asha}:reinvite"),
            None,
            None,
        )
        .await?;
    assert_eq!(active.status, StatusCode::CONFLICT);
    assert_eq!(class(&active.body), Some(PERSON_NOT_PENDING));
    for unknown in [
        PersonId::from_uuid(Uuid::new_v4()).to_string(),
        TeamId::from_uuid(Uuid::new_v4()).to_string(),
        "nope".to_owned(),
    ] {
        let missing = w
            .call(
                &write,
                "POST",
                &format!("{BASE}/{unknown}:reinvite"),
                None,
                None,
            )
            .await?;
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{unknown}");
    }
    assert_eq!(w.records("person.reinvite").await?.len(), 1);
    assert_eq!(w.failed("person.reinvite").await?, 1);
    Ok(())
}

/// Under `passkey_only` an accept opens a restricted session and leaves the person `pending`. A new code ends it, also
/// while the new code is live, and only the new code's session can go on.
#[tokio::test]
async fn a_reinvite_ends_the_sessions_the_earlier_code_opened() -> TestResult {
    const BEGIN: &str = "/api/v1/me/credentials/passkey:begin";
    let w = World::new().await?;
    let write = w.session().await?;
    w.exec(
        None,
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', '\"passkey_only\"') \
         ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
        &[w.org],
    )
    .await?;
    let added = add(&w, &write, "Bo", "bo@example.com").await?;
    let id = text(&added.body, "/person/id")?.to_owned();
    let accept = async |code: &str| -> Result<String, Box<dyn Error>> {
        let uri = format!("{INVITATIONS}/{code}:accept");
        let opened = w.call("", "POST", &uri, None, Some(json!({}))).await?;
        assert_eq!(opened.status, StatusCode::OK, "{}", opened.body);
        let cookie = opened.cookie.ok_or("no cookie")?;
        let pair = cookie.split(';').next().ok_or("an empty cookie")?;
        let (_, session) = pair.split_once('=').ok_or("no cookie value")?;
        Ok(session.to_owned())
    };
    let earlier = accept(text(&added.body, "/invitation/code")?).await?;
    let begun = w.call(&earlier, "POST", BEGIN, None, None).await?;
    assert_eq!(begun.status, StatusCode::OK, "{}", begun.body);

    let again = w
        .call(&write, "POST", &format!("{BASE}/{id}:reinvite"), None, None)
        .await?;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    let ended = w.call(&earlier, "POST", BEGIN, None, None).await?;
    assert_eq!(ended.status, StatusCode::UNAUTHORIZED, "{}", ended.body);

    let later = accept(text(&again.body, "/code")?).await?;
    let begun = w.call(&later, "POST", BEGIN, None, None).await?;
    assert_eq!(begun.status, StatusCode::OK, "{}", begun.body);
    let ended = w.call(&earlier, "POST", BEGIN, None, None).await?;
    assert_eq!(ended.status, StatusCode::UNAUTHORIZED, "{}", ended.body);
    Ok(())
}

#[tokio::test]
async fn every_code_that_does_not_work_is_one_404() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let expired = add(&w, &write, "Bo", "bo@example.com").await?;
    let bo = text(&expired.body, "/person/id")?
        .parse::<PersonId>()?
        .as_uuid();
    w.exec(
        None,
        "UPDATE invitations SET expires_at = clock_timestamp() - interval '1 second' \
         WHERE org_id = $1 AND principal_id = $2",
        &[w.org, bo],
    )
    .await?;
    let activated = add(&w, &write, "Cy", "cy@example.com").await?;
    let cy = text(&activated.body, "/person/id")?
        .parse::<PersonId>()?
        .as_uuid();
    w.exec(
        None,
        "UPDATE principals SET state = 'active' WHERE org_id = $1 AND id = $2",
        &[w.org, cy],
    )
    .await?;
    let live = text(&expired.body, "/invitation/code")?;
    // Another organization's id in the text: its rows are not this one's.
    let elsewhere = format!(
        "kinv_{}_{}",
        krishiv_platform_types::OrgId::from_uuid(Uuid::new_v4())
            .to_string()
            .split_once('_')
            .map_or("", |(_, b)| b),
        &live[live.len() - 52..]
    );
    let mut tampered = live.to_owned();
    tampered.pop();
    tampered.push(if live.ends_with('0') { '1' } else { '0' });
    let nope = read(&w, "nope").await?;
    assert_eq!(nope.status, StatusCode::NOT_FOUND);
    for code in [
        live.to_owned(),
        text(&activated.body, "/invitation/code")?.to_owned(),
        elsewhere,
        tampered,
        "kinv_x".to_owned(),
        "kpat_abc".to_owned(),
    ] {
        let answer = read(&w, &code).await?;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{code}");
        assert_eq!(
            answer.body.pointer("/error/code"),
            nope.body.pointer("/error/code")
        );
        assert_eq!(
            answer.body.pointer("/error/message"),
            nope.body.pointer("/error/message")
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_rename_needs_the_version_and_a_no_op_writes_nothing() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let added = add(&w, &write, "Bo", "bo@example.com").await?;
    let id = text(&added.body, "/person/id")?.to_owned();
    let uri = format!("{BASE}/{id}");
    let stale = w
        .call(
            &write,
            "PATCH",
            &uri,
            Some("\"7\""),
            Some(json!({"name": "Bo Li"})),
        )
        .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let renamed = w
        .call(
            &write,
            "PATCH",
            &uri,
            Some("\"1\""),
            Some(json!({"name": " Bo Li "})),
        )
        .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(text(&renamed.body, "/name")?, "Bo Li");
    assert_eq!(renamed.etag.as_deref(), Some("\"2\""));
    for body in [json!({"name": "Bo Li"}), json!({})] {
        let same = w
            .call(&write, "PATCH", &uri, Some("\"2\""), Some(body))
            .await?;
        assert_eq!(same.status, StatusCode::OK);
        assert_eq!(same.etag.as_deref(), Some("\"2\""));
    }
    let bad = w
        .call(
            &write,
            "PATCH",
            &uri,
            Some("\"2\""),
            Some(json!({"name": ""})),
        )
        .await?;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    let unknown = w
        .call(
            &write,
            "PATCH",
            &format!("{BASE}/nope"),
            Some("\"1\""),
            Some(json!({"name": "X"})),
        )
        .await?;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(
        w.records("person.update").await?,
        vec![(Some(id), Some("Bo Li".to_owned()))]
    );
    assert_eq!(w.failed("person.update").await?, 2);
    Ok(())
}

#[tokio::test]
async fn a_read_token_changes_nothing() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let read_token = w.token(TokenScope::Read).await?;
    let added = add(&w, &write, "Bo", "bo@example.com").await?;
    let id = text(&added.body, "/person/id")?.to_owned();
    assert_eq!(
        w.call(&read_token, "GET", BASE, None, None).await?.status,
        StatusCode::OK
    );
    for (method, uri, if_match, body) in [
        (
            "POST",
            BASE.to_owned(),
            None,
            Some(json!({"name": "C", "email": "c@example.com"})),
        ),
        (
            "PATCH",
            format!("{BASE}/{id}"),
            Some("\"1\""),
            Some(json!({"name": "C"})),
        ),
        ("POST", format!("{BASE}/{id}:reinvite"), None, None),
    ] {
        let refused = w.call(&read_token, method, &uri, if_match, body).await?;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    Ok(())
}

#[tokio::test]
async fn a_token_cannot_add_reinvite_or_reset() -> TestResult {
    let w = World::new().await?;
    let console = w.session().await?;
    let write = w.token(TokenScope::Write).await?;
    let added = add(&w, &console, "Bo", "bo@example.com").await?;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let id = text(&added.body, "/person/id")?.to_owned();
    for (uri, body) in [
        (
            BASE.to_owned(),
            Some(json!({"name": "C", "email": "c@example.com"})),
        ),
        (format!("{BASE}/{id}:reinvite"), None),
        (format!("{BASE}/{id}:reset-credentials"), None),
    ] {
        let refused = w.call(&write, "POST", &uri, None, body).await?;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{uri}: {}",
            refused.body
        );
        assert_eq!(
            class(&refused.body),
            Some("KRISHIV_SESSION_REQUIRED"),
            "{uri}"
        );
    }
    assert_eq!(w.records("person.add").await?.len(), 1);
    assert!(w.records("person.reinvite").await?.is_empty());
    assert!(w.records("person.reset_credentials").await?.is_empty());
    // A rename hands out no code: a `write` token may make it.
    let renamed = w
        .call(
            &write,
            "PATCH",
            &format!("{BASE}/{id}"),
            added.etag.as_deref(),
            Some(json!({"name": "Bo Li"})),
        )
        .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    Ok(())
}

/// Bo, added and then signed in (`active`), with a password, a session, a personal and a CLI token, and an MCP token
/// id in `ws`; Bo's id.
async fn active_bo(w: &World, write: &str, ws: Uuid) -> Result<Uuid, Box<dyn Error>> {
    let added = add(w, write, "Bo", "bo@example.com").await?;
    let bo = text(&added.body, "/person/id")?
        .parse::<PersonId>()?
        .as_uuid();
    w.exec(
        None,
        "UPDATE principals SET state = 'active' WHERE org_id = $1 AND id = $2",
        &[w.org, bo],
    )
    .await?;
    w.exec(
        None,
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
         VALUES ($1, gen_random_uuid(), $2, 'password', uuid_send(gen_random_uuid()))",
        &[w.org, bo],
    )
    .await?;
    w.exec(
        None,
        "INSERT INTO sessions (org_id, id, hash, principal_id, expires_at) \
         VALUES ($1, gen_random_uuid(), uuid_send(gen_random_uuid()), $2, now() + interval '1 hour')",
        &[w.org, bo],
    )
    .await?;
    w.token_of(bo, TokenKind::Personal, TokenScope::Read)
        .await?;
    w.token_of(bo, TokenKind::Cli, TokenScope::Read).await?;
    w.exec(
        Some(ws),
        "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at) \
         VALUES ($1, $2, gen_random_uuid()::text, $3, 'client', now() + interval '1 hour')",
        &[w.org, ws, bo],
    )
    .await?;
    Ok(bo)
}

const CREDENTIALS: &str =
    "SELECT count(*) FROM credentials WHERE org_id = $1 AND principal_id = $2";
const SESSIONS: &str = "SELECT count(*) FROM sessions WHERE org_id = $1 AND principal_id = $2";
const PERSONAL: &str =
    "SELECT count(*) FROM api_tokens WHERE org_id = $1 AND principal_id = $2 AND kind = 'personal'";
const CLI: &str =
    "SELECT count(*) FROM api_tokens WHERE org_id = $1 AND principal_id = $2 AND kind = 'cli'";
const MCP: &str = "SELECT count(*) FROM mcp_token_ids WHERE org_id = $1 AND principal_id = $2";

#[tokio::test]
async fn a_reset_ends_every_way_in_and_a_second_voids_the_first_code() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    // The admin's own token, which the reset of another person must leave.
    w.token(TokenScope::Read).await?;
    let ws = w.workspace("sales").await?;
    let bo = active_bo(&w, &write, ws).await?;
    // A CLI device request Bo approved and the CLI has not redeemed yet.
    w.exec(
        None,
        "INSERT INTO device_requests (org_id, id, device_hash, user_hash, client_name, expires_at, state, \
         principal_id, decided_at) VALUES ($1, gen_random_uuid(), sha256('d'), sha256('u'), 'cli', \
         now() + interval '10 minutes', 'approved', $2, now())",
        &[w.org, bo],
    )
    .await?;
    let path = format!("{BASE}/{}:reset-credentials", PersonId::from_uuid(bo));
    let reset = w.call(&write, "POST", &path, None, None).await?;
    assert_eq!(reset.status, StatusCode::OK, "{}", reset.body);
    let first = text(&reset.body, "/code")?.to_owned();
    assert!(first.starts_with("kinv_"), "{first}");
    let soon = "SELECT count(*) FROM invitations WHERE org_id = $1 AND principal_id = $2 AND kind = 'reset' \
                AND used_at IS NULL AND expires_at > now() + interval '23 hours' \
                AND expires_at <= now() + interval '24 hours'";
    assert_eq!(w.count(None, soon, bo).await?, 1, "good for 24 hours");
    for (what, sql) in [
        ("credentials", CREDENTIALS),
        ("sessions", SESSIONS),
        ("personal tokens", PERSONAL),
        ("CLI tokens", CLI),
    ] {
        assert_eq!(w.count(None, sql, bo).await?, 0, "{what}");
    }
    assert_eq!(w.count(Some(ws), MCP, bo).await?, 0, "MCP token ids");
    let approved = "SELECT count(*) FROM device_requests WHERE org_id = $1 AND principal_id = $2 \
                    AND state = 'approved'";
    assert_eq!(
        w.count(None, approved, bo).await?,
        0,
        "approved device requests"
    );
    // The admin's own token is untouched.
    assert_eq!(w.count(None, PERSONAL, w.asha).await?, 1);
    let page = read(&w, &first).await?;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);

    let again = w.call(&write, "POST", &path, None, None).await?;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    let second = text(&again.body, "/code")?.to_owned();
    assert_eq!(read(&w, &first).await?.status, StatusCode::NOT_FOUND);
    assert_eq!(read(&w, &second).await?.status, StatusCode::OK);
    assert_eq!(
        w.records("person.reset_credentials").await?,
        vec![
            (
                Some(PersonId::from_uuid(bo).to_string()),
                Some("Bo".to_owned())
            );
            2
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_reset_refuses_the_caller_a_person_not_active_and_oidc_only() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let reset = |id: String| format!("{BASE}/{id}:reset-credentials");

    let own = w
        .call(
            &write,
            "POST",
            &reset(PersonId::from_uuid(w.asha).to_string()),
            None,
            None,
        )
        .await?;
    assert_eq!(own.status, StatusCode::BAD_REQUEST, "{}", own.body);
    assert_eq!(class(&own.body), Some(RESET_SELF));

    let added = add(&w, &write, "Bo", "bo@example.com").await?;
    let bo = text(&added.body, "/person/id")?.to_owned();
    let pending = w
        .call(&write, "POST", &reset(bo.clone()), None, None)
        .await?;
    assert_eq!(pending.status, StatusCode::CONFLICT, "{}", pending.body);
    assert_eq!(class(&pending.body), Some(PERSON_NOT_ACTIVE));
    // The pending person's invitation still works: a refused reset changed nothing.
    let code = text(&added.body, "/invitation/code")?;
    assert_eq!(read(&w, code).await?.status, StatusCode::OK);

    for unknown in [
        PersonId::from_uuid(Uuid::new_v4()).to_string(),
        TeamId::from_uuid(Uuid::new_v4()).to_string(),
    ] {
        let missing = w
            .call(&write, "POST", &reset(unknown.clone()), None, None)
            .await?;
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{unknown}");
    }

    w.exec(
        None,
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', '\"oidc_only\"') \
         ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
        &[w.org],
    )
    .await?;
    let oidc = w.call(&write, "POST", &reset(bo), None, None).await?;
    assert_eq!(oidc.status, StatusCode::CONFLICT, "{}", oidc.body);
    assert_eq!(class(&oidc.body), Some(RESET_OIDC_ONLY));
    // Nobody by that id: the same answer as without the setting, and no record.
    let nobody = PersonId::from_uuid(Uuid::new_v4()).to_string();
    let missing = w.call(&write, "POST", &reset(nobody), None, None).await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
    assert!(w.records("person.reset_credentials").await?.is_empty());
    assert_eq!(w.failed("person.reset_credentials").await?, 3);
    Ok(())
}

#[tokio::test]
async fn a_revoke_all_ends_sessions_and_cli_tokens_and_keeps_the_rest() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let ws = w.workspace("sales").await?;
    let bo = active_bo(&w, &write, ws).await?;
    let path = format!("{BASE}/{}/sessions:revoke-all", PersonId::from_uuid(bo));
    let revoked = w.call(&write, "POST", &path, None, None).await?;
    assert_eq!(revoked.status, StatusCode::NO_CONTENT, "{}", revoked.body);
    assert_eq!(w.count(None, SESSIONS, bo).await?, 0);
    assert_eq!(w.count(None, CLI, bo).await?, 0);
    assert_eq!(w.count(None, PERSONAL, bo).await?, 1);
    assert_eq!(w.count(None, CREDENTIALS, bo).await?, 1);
    assert_eq!(w.count(Some(ws), MCP, bo).await?, 1);
    let again = w.call(&write, "POST", &path, None, None).await?;
    assert_eq!(again.status, StatusCode::NO_CONTENT);
    assert_eq!(w.records("session.revoke_all").await?.len(), 2);

    let unknown = format!(
        "{BASE}/{}/sessions:revoke-all",
        PersonId::from_uuid(Uuid::new_v4())
    );
    assert_eq!(
        w.call(&write, "POST", &unknown, None, None).await?.status,
        StatusCode::NOT_FOUND
    );
    let read_only = w.token(TokenScope::Read).await?;
    assert_ne!(
        w.call(&read_only, "POST", &path, None, None).await?.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(w.records("session.revoke_all").await?.len(), 2);
    Ok(())
}

const STATE: &str =
    "SELECT count(*) FROM principals WHERE org_id = $1 AND id = $2 AND state = 'deactivated'";
const EVENTS: &str = "SELECT count(*) FROM outbox WHERE org_id = $1 AND subject_id = $2 \
                      AND type = 'principal.state_changed'";

#[tokio::test]
async fn a_deactivate_ends_every_way_in_and_a_reactivate_lets_the_person_back() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let ws = w.workspace("sales").await?;
    let bo = active_bo(&w, &write, ws).await?;
    let id = PersonId::from_uuid(bo);
    let off = w
        .call(
            &write,
            "POST",
            &format!("{BASE}/{id}:deactivate"),
            None,
            Some(json!({})),
        )
        .await?;
    assert_eq!(off.status, StatusCode::OK, "{}", off.body);
    assert_eq!(text(&off.body, "/state")?, "deactivated");
    assert_eq!(w.count(None, STATE, bo).await?, 1);
    for (what, sql) in [
        ("sessions", SESSIONS),
        ("personal tokens", PERSONAL),
        ("CLI tokens", CLI),
    ] {
        assert_eq!(w.count(None, sql, bo).await?, 0, "{what}");
    }
    assert_eq!(w.count(Some(ws), MCP, bo).await?, 0, "MCP token ids");
    // Credentials stay: a reactivated person signs in as before.
    assert_eq!(w.count(None, CREDENTIALS, bo).await?, 1);
    assert_eq!(w.count(None, EVENTS, bo).await?, 1);

    // Deactivated already: answered as it is, no second record or event.
    let again = w
        .call(
            &write,
            "POST",
            &format!("{BASE}/{id}:deactivate"),
            None,
            Some(json!({})),
        )
        .await?;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(w.records("person.deactivate").await?.len(), 1);
    assert_eq!(w.count(None, EVENTS, bo).await?, 1);

    let on = w
        .call(
            &write,
            "POST",
            &format!("{BASE}/{id}:reactivate"),
            None,
            None,
        )
        .await?;
    assert_eq!(on.status, StatusCode::OK, "{}", on.body);
    assert_eq!(text(&on.body, "/state")?, "active");
    assert_eq!(w.count(None, EVENTS, bo).await?, 2);
    assert_eq!(
        w.count(None, PERSONAL, bo).await?,
        0,
        "old tokens stay deleted"
    );
    let still = w
        .call(
            &write,
            "POST",
            &format!("{BASE}/{id}:reactivate"),
            None,
            None,
        )
        .await?;
    assert_eq!(still.status, StatusCode::OK, "{}", still.body);
    assert_eq!(
        w.records("person.reactivate").await?,
        vec![(Some(id.to_string()), Some("Bo".to_owned()))]
    );
    Ok(())
}

/// `POST {BASE}/{person}:{verb}` by `write` (a deactivate with an empty object); the answer.
async fn act(w: &World, write: &str, person: &str, verb: &str) -> Result<Answer, Box<dyn Error>> {
    let body = (verb == "deactivate").then(|| json!({}));
    w.call(
        write,
        "POST",
        &format!("{BASE}/{person}:{verb}"),
        None,
        body,
    )
    .await
}

/// A shared result of `$3` in the workspace `$2`.
const SHARE: &str = "INSERT INTO result_shares (org_id, workspace_id, id, sharer, statement_id, title, ends_at) \
     VALUES ($1, $2, gen_random_uuid(), $3, gen_random_uuid(), 't', now() + interval '1 day')";
/// `$3` on the list of every share in the workspace `$2`.
const SHARED_WITH: &str = "INSERT INTO result_share_people (org_id, workspace_id, share_id, principal) \
     SELECT org_id, workspace_id, id, $3 FROM result_shares WHERE org_id = $1 AND workspace_id = $2";
/// `$3` as a member of the workspace `$2`, added by `$4`.
const JOIN: &str = "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
     VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING";
const LIVE_SHARES: &str = "SELECT count(*) FROM result_shares \
     WHERE org_id = $1 AND sharer = $2 AND state IN ('copying', 'ready')";
const GONE_SHARES: &str = "SELECT count(*) FROM result_shares \
     WHERE org_id = $1 AND sharer = $2 AND state = 'ended' AND end_reason = 'sharer_gone'";

#[tokio::test]
async fn a_deactivate_ends_the_persons_shared_results_in_every_workspace_for_good() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let spaces = [w.workspace("sales").await?, w.workspace("ops").await?];
    let bo = active_bo(&w, &write, spaces[0]).await?;
    let other = principal(&w, "person", "active", "cy").await?;
    let reader = principal(&w, "person", "active", "di").await?;
    for ws in spaces {
        for member in [bo, other, reader] {
            w.exec(Some(ws), JOIN, &[w.org, ws, member, reader]).await?;
        }
        for sharer in [bo, other] {
            w.exec(Some(ws), SHARE, &[w.org, ws, sharer]).await?;
        }
        w.exec(Some(ws), SHARED_WITH, &[w.org, ws, reader]).await?;
    }
    let id = PersonId::from_uuid(bo).to_string();
    for verb in ["deactivate", "reactivate"] {
        let answer = act(&w, &write, &id, verb).await?;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        for ws in spaces {
            assert_eq!(w.count(Some(ws), LIVE_SHARES, bo).await?, 0, "{verb}");
            assert_eq!(w.count(Some(ws), GONE_SHARES, bo).await?, 1, "{verb}");
            assert_eq!(w.count(Some(ws), LIVE_SHARES, other).await?, 1, "{verb}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_person_who_never_accepted_is_reactivated_as_pending() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let ws = w.workspace("sales").await?;
    // Deactivated while `pending`: back to `pending`, and a reinvite works again.
    let added = add(&w, &write, "Cy", "cy@example.com").await?;
    let cy = text(&added.body, "/person/id")?.to_owned();
    assert_eq!(
        act(&w, &write, &cy, "deactivate").await?.status,
        StatusCode::OK
    );
    let on = act(&w, &write, &cy, "reactivate").await?;
    assert_eq!(on.status, StatusCode::OK, "{}", on.body);
    assert_eq!(text(&on.body, "/state")?, "pending");
    let reinvited = act(&w, &write, &cy, "reinvite").await?;
    assert_eq!(reinvited.status, StatusCode::OK, "{}", reinvited.body);

    // Reset (credentials gone) and then deactivated: `pending` as well.
    let bo = active_bo(&w, &write, ws).await?;
    let id = PersonId::from_uuid(bo).to_string();
    let reset = act(&w, &write, &id, "reset-credentials").await?;
    assert_eq!(reset.status, StatusCode::OK, "{}", reset.body);
    assert_eq!(
        act(&w, &write, &id, "deactivate").await?.status,
        StatusCode::OK
    );
    let back = act(&w, &write, &id, "reactivate").await?;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    assert_eq!(text(&back.body, "/state")?, "pending");
    assert_eq!(w.count(None, EVENTS, bo).await?, 2);
    assert_eq!(w.records("person.reactivate").await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn an_admin_with_no_way_in_is_not_reactivated() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let ws = w.workspace("sales").await?;
    // Bo has a password alone, which the default `sign_in.methods` does not accept.
    let bo = active_bo(&w, &write, ws).await?;
    let id = PersonId::from_uuid(bo).to_string();
    w.exec(
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, bo],
    )
    .await?;
    let off = act(&w, &write, &id, "deactivate").await?;
    assert_eq!(off.status, StatusCode::OK, "{}", off.body);
    let refused = act(&w, &write, &id, "reactivate").await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(ADMINS_WOULD_LOSE_ACCESS));
    assert_eq!(
        refused.body.pointer("/error/details/admins"),
        Some(&json!([{ "id": id, "name": "Bo" }])),
        "{}",
        refused.body
    );
    assert_eq!(w.failed("person.reactivate").await?, 1);
    assert_eq!(w.records("person.reactivate").await?.len(), 0);

    // With a second step the same call passes.
    w.exec(
        None,
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
         VALUES ($1, gen_random_uuid(), $2, 'totp', uuid_send(gen_random_uuid()))",
        &[w.org, bo],
    )
    .await?;
    let on = act(&w, &write, &id, "reactivate").await?;
    assert_eq!(on.status, StatusCode::OK, "{}", on.body);
    assert_eq!(text(&on.body, "/state")?, "active");
    Ok(())
}

/// A role change holds the admin bindings and then takes the person's row. A deactivate with a `reassign_to` waits for
/// the bindings and holds no person's row meanwhile, so the two never wait for each other.
#[tokio::test]
async fn a_deactivate_waits_for_a_role_change_before_it_holds_a_person() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let ws = w.workspace("sales").await?;
    let bo = active_bo(&w, &write, ws).await?;
    let path = format!("{BASE}/{}:deactivate", PersonId::from_uuid(bo));
    let body = json!({ "reassign_to": PersonId::from_uuid(w.asha).to_string() });

    let mut change = w.db.store.organization(w.org).await?;
    sqlx::query(
        "SELECT 1 FROM org_role_bindings WHERE org_id = $1 AND role = 'org_admin' FOR UPDATE",
    )
    .bind(w.org)
    .execute(&mut *change)
    .await?;
    let role_change = async {
        // Long enough for the deactivate to reach its first lock; a shorter wait can only let the test pass early.
        tokio::time::sleep(Duration::from_millis(500)).await;
        sqlx::query(
            "SELECT 1 FROM principals WHERE org_id = $1 AND id = $2 FOR NO KEY UPDATE NOWAIT",
        )
        .bind(w.org)
        .bind(bo)
        .execute(&mut *change)
        .await?;
        change.commit().await?;
        Ok::<(), Box<dyn Error>>(())
    };
    let (deactivated, changed) =
        tokio::join!(w.call(&write, "POST", &path, None, Some(body)), role_change);
    changed?;
    let deactivated = deactivated?;
    assert_eq!(deactivated.status, StatusCode::OK, "{}", deactivated.body);
    Ok(())
}

#[tokio::test]
async fn a_deactivate_refuses_the_caller_and_the_last_admin() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let ws = w.workspace("sales").await?;
    let own = w
        .call(
            &write,
            "POST",
            &format!("{BASE}/{}:deactivate", PersonId::from_uuid(w.asha)),
            None,
            Some(json!({})),
        )
        .await?;
    assert_eq!(own.status, StatusCode::BAD_REQUEST, "{}", own.body);
    assert_eq!(class(&own.body), Some(DEACTIVATE_SELF));

    // Bo is the only active organization admin once Asha's binding is gone.
    let bo = active_bo(&w, &write, ws).await?;
    w.exec(
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, bo],
    )
    .await?;
    w.exec(
        None,
        "DELETE FROM org_role_bindings WHERE org_id = $1 AND principal_id = $2",
        &[w.org, w.asha],
    )
    .await?;
    let path = format!("{BASE}/{}:deactivate", PersonId::from_uuid(bo));
    let last = w.call(&write, "POST", &path, None, Some(json!({}))).await?;
    assert_eq!(last.status, StatusCode::CONFLICT, "{}", last.body);
    assert_eq!(class(&last.body), Some(LAST_ADMIN));
    assert_eq!(w.count(None, STATE, bo).await?, 0);
    assert_eq!(w.count(None, SESSIONS, bo).await?, 1, "nothing was deleted");

    w.exec(
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, w.asha],
    )
    .await?;
    let done = w.call(&write, "POST", &path, None, Some(json!({}))).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(w.records("person.deactivate").await?.len(), 1);
    assert_eq!(w.failed("person.deactivate").await?, 2);
    Ok(())
}

/// A live catalog in `ws` owned by `owner`; its id.
async fn catalog(w: &World, ws: Uuid, name: &str, owner: Uuid) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = w.db.store.workspace(w.org, ws).await?;
    sqlx::query(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, $3, $4, $4, 'managed', $5, $5)",
    )
    .bind(w.org)
    .bind(ws)
    .bind(id)
    .bind(name)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// The owner and version of the catalog `id` in `ws`.
async fn catalog_owner(w: &World, ws: Uuid, id: Uuid) -> Result<(Uuid, i64), Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, ws).await?;
    let row =
        sqlx::query_as("SELECT owner_id, version FROM catalogs WHERE org_id = $1 AND id = $2")
            .bind(w.org)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    tx.rollback().await?;
    Ok(row)
}

/// An `active` person or a `team` named `name`; its id.
async fn principal(w: &World, kind: &str, state: &str, name: &str) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = w.db.store.organization(w.org).await?;
    let email = (kind == "person").then(|| format!("{name}@example.com"));
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, $3, $4, $4, $5, $5, $6)",
    )
    .bind(w.org)
    .bind(id)
    .bind(kind)
    .bind(name)
    .bind(email)
    .bind(state)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

#[tokio::test]
async fn a_reassign_checks_the_new_owner_and_moves_every_owned_object() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let sales = w.workspace("sales").await?;
    let ops = w.workspace("ops").await?;
    let bo = active_bo(&w, &write, sales).await?;
    let bo_id = PersonId::from_uuid(bo);
    let first = catalog(&w, sales, "bo_sales", bo).await?;
    let second = catalog(&w, ops, "bo_ops", bo).await?;
    let others = catalog(&w, sales, "asha_sales", w.asha).await?;
    let cy = principal(&w, "person", "active", "cy").await?;
    let dee = principal(&w, "person", "pending", "dee").await?;
    let team = principal(&w, "team", "active", "analysts").await?;

    let owned = w
        .call(&write, "GET", &format!("{BASE}/{bo_id}/owned"), None, None)
        .await?;
    assert_eq!(owned.status, StatusCode::OK, "{}", owned.body);
    let mut listed: Vec<(String, String)> = owned.body["items"]
        .as_array()
        .ok_or("items")?
        .iter()
        .map(|o| (o["workspace"].to_string(), o["id"].to_string()))
        .collect();
    listed.sort();
    let mut expected = vec![
        (
            json!(WorkspaceId::from_uuid(sales).to_string()).to_string(),
            json!(CatalogId::from_uuid(first).to_string()).to_string(),
        ),
        (
            json!(WorkspaceId::from_uuid(ops).to_string()).to_string(),
            json!(CatalogId::from_uuid(second).to_string()).to_string(),
        ),
    ];
    expected.sort();
    assert_eq!(listed, expected, "{}", owned.body);

    let path = format!("{BASE}/{bo_id}:deactivate");
    for (target, want, status) in [
        (bo_id.to_string(), REASSIGN_SELF, StatusCode::BAD_REQUEST),
        (
            PersonId::from_uuid(Uuid::new_v4()).to_string(),
            REASSIGN_UNKNOWN,
            StatusCode::BAD_REQUEST,
        ),
        (
            "not an id".to_owned(),
            REASSIGN_UNKNOWN,
            StatusCode::BAD_REQUEST,
        ),
        // Cy's id with a team's prefix names no principal.
        (
            TeamId::from_uuid(cy).to_string(),
            REASSIGN_UNKNOWN,
            StatusCode::BAD_REQUEST,
        ),
        (
            PersonId::from_uuid(dee).to_string(),
            REASSIGN_INACTIVE,
            StatusCode::BAD_REQUEST,
        ),
        (
            TeamId::from_uuid(team).to_string(),
            REASSIGN_KIND,
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let refused = w
            .call(
                &write,
                "POST",
                &path,
                None,
                Some(json!({"reassign_to": target})),
            )
            .await?;
        assert_eq!(refused.status, status, "{target}: {}", refused.body);
        assert_eq!(
            class(&refused.body),
            Some(want),
            "{target}: {}",
            refused.body
        );
    }

    // Cy is a member of sales only: ops is listed and nothing moves.
    w.exec(
        Some(sales),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        &[w.org, sales, cy],
    )
    .await?;
    let cy_id = PersonId::from_uuid(cy).to_string();
    let outside = w
        .call(
            &write,
            "POST",
            &path,
            None,
            Some(json!({"reassign_to": cy_id})),
        )
        .await?;
    assert_eq!(outside.status, StatusCode::CONFLICT, "{}", outside.body);
    assert_eq!(class(&outside.body), Some(REASSIGN_NOT_MEMBER));
    assert_eq!(
        outside.body.pointer("/error/details/workspaces"),
        Some(&json!([WorkspaceId::from_uuid(ops).to_string()])),
        "{}",
        outside.body
    );
    assert_eq!(catalog_owner(&w, sales, first).await?, (bo, 1));
    assert_eq!(w.count(None, STATE, bo).await?, 0);
    assert!(w.records("person.deactivate").await?.is_empty());
    assert_eq!(w.failed("person.deactivate").await?, 7);

    w.exec(
        Some(ops),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        &[w.org, ops, cy],
    )
    .await?;
    let moved = w
        .call(
            &write,
            "POST",
            &path,
            None,
            Some(json!({"reassign_to": cy_id})),
        )
        .await?;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.body);
    assert_eq!(catalog_owner(&w, sales, first).await?, (cy, 2));
    assert_eq!(catalog_owner(&w, ops, second).await?, (cy, 2));
    assert_eq!(catalog_owner(&w, sales, others).await?, (w.asha, 1));
    let after = w
        .call(&write, "GET", &format!("{BASE}/{bo_id}/owned"), None, None)
        .await?;
    assert_eq!(after.body["items"], json!([]), "{}", after.body);

    let mut tx = w.db.store.organization(w.org).await?;
    let (details,): (Value,) = sqlx::query_as(
        "SELECT details FROM org_audit_records WHERE action = 'person.deactivate' AND outcome = 'allowed'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(details["reassigned_to"], json!(cy_id), "{details}");
    assert_eq!(details["moved_count"], json!("2"), "{details}");
    let moved_list = details["moved"].as_str().ok_or("moved")?;
    for id in [first, second] {
        assert!(
            moved_list.contains(&CatalogId::from_uuid(id).to_string()),
            "{moved_list}"
        );
    }
    Ok(())
}

/// A deleted workspace is as the trash: what the person owns there is neither listed nor moved, and the new owner
/// need not be its member. Once it is restored the rule is back.
#[tokio::test]
async fn a_deleted_workspaces_objects_do_not_hold_up_a_reassign() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let sales = w.workspace("sales").await?;
    let old = w.workspace("old").await?;
    let bo = active_bo(&w, &write, sales).await?;
    let bo_id = PersonId::from_uuid(bo);
    let live = catalog(&w, sales, "bo_sales", bo).await?;
    let hidden = catalog(&w, old, "bo_old", bo).await?;
    let cy = principal(&w, "person", "active", "cy").await?;
    w.exec(
        Some(sales),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        &[w.org, sales, cy],
    )
    .await?;
    w.exec(
        None,
        "UPDATE workspaces SET deleted_at = now(), purge_after = now() + interval '7 days' \
         WHERE org_id = $1 AND id = $2",
        &[w.org, old],
    )
    .await?;

    let owned = w
        .call(&write, "GET", &format!("{BASE}/{bo_id}/owned"), None, None)
        .await?;
    let items = owned.body["items"].as_array().ok_or("items")?;
    assert_eq!(items.len(), 1, "{}", owned.body);
    let path = format!("{BASE}/{bo_id}:deactivate");
    let to_cy = json!({"reassign_to": PersonId::from_uuid(cy).to_string()});
    let moved = w
        .call(&write, "POST", &path, None, Some(to_cy.clone()))
        .await?;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.body);
    assert_eq!(catalog_owner(&w, sales, live).await?, (cy, 2));
    assert_eq!(catalog_owner(&w, old, hidden).await?, (bo, 1));

    w.exec(
        None,
        "UPDATE workspaces SET deleted_at = NULL, purge_after = NULL WHERE org_id = $1 AND id = $2",
        &[w.org, old],
    )
    .await?;
    let refused = w.call(&write, "POST", &path, None, Some(to_cy)).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(REASSIGN_NOT_MEMBER));
    Ok(())
}

/// A password the rules take.
const NEW_PASSWORD: &str = "correct horse battery staple";

/// `POST /auth/invitations/{code}:accept` without a session, as the invite page sends it.
async fn accept(w: &World, code: &str, body: Value) -> Result<Answer, Box<dyn Error>> {
    w.call(
        "",
        "POST",
        &format!("{INVITATIONS}/{code}:accept"),
        None,
        Some(body),
    )
    .await
}

/// `(state, version, enrolment window open, passwords)` of the person with `email`.
async fn person_row(w: &World, email: &str) -> Result<(String, i64, bool, i64), Box<dyn Error>> {
    let mut tx = w.db.store.organization(w.org).await?;
    let row = sqlx::query_as(
        "SELECT p.state, p.version::bigint, \
                coalesce(p.enrol_until BETWEEN now() + interval '23 hours' AND now() + interval '25 hours', false), \
                (SELECT count(*) FROM credentials c WHERE c.org_id = p.org_id AND c.principal_id = p.id \
                   AND c.kind = 'password') \
         FROM principals p WHERE p.org_id = $1 AND p.email_key = $2",
    )
    .bind(w.org)
    .bind(email)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(row)
}

/// `(principal, details)` of the `person.accept` records, oldest first.
async fn accepts(w: &World) -> Result<Vec<(Option<String>, Option<Value>)>, Box<dyn Error>> {
    let mut tx = w.db.store.organization(w.org).await?;
    let rows = sqlx::query_as(
        "SELECT principal_id, details FROM org_audit_records WHERE action = 'person.accept' ORDER BY at, id",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows)
}

#[tokio::test]
async fn an_invited_person_sets_a_password_once_and_gets_an_enrolment_session() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let added = add(&w, &write, "Bo Li", "bo@example.com").await?;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let code = text(&added.body, "/invitation/code")?.to_owned();
    let person = text(&added.body, "/person/id")?.to_owned();

    // Refused passwords write nothing and leave the code live.
    for body in [json!({}), json!({"password": "short"})] {
        let refused = accept(&w, &code, body).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert!(refused.cookie.is_none());
        assert_eq!(read(&w, &code).await?.status, StatusCode::OK);
    }
    assert_eq!(
        person_row(&w, "bo@example.com").await?,
        ("pending".to_owned(), 1, false, 0)
    );
    assert!(accepts(&w).await?.is_empty());

    let done = accept(&w, &code, json!({"password": NEW_PASSWORD})).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(done.body, json!({"state": "enrol"}));
    let cookie = done.cookie.as_deref().ok_or("no cookie")?;
    assert!(
        cookie.starts_with(&format!("{}=kses_", session::COOKIE)),
        "another cookie"
    );
    assert!(cookie.contains("HttpOnly"));
    assert_eq!(
        person_row(&w, "bo@example.com").await?,
        ("active".to_owned(), 2, true, 1)
    );
    assert_eq!(
        accepts(&w).await?,
        [(
            Some(person),
            Some(json!({"purpose": "invite", "method": "password", "state": "enrol"}))
        )]
    );

    // Used up: the read and a second accept answer as an unknown code does.
    let again = accept(&w, &code, json!({"password": NEW_PASSWORD})).await?;
    assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);
    assert!(again.cookie.is_none());
    assert_eq!(read(&w, &code).await?.status, StatusCode::NOT_FOUND);
    assert_eq!(accepts(&w).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_reset_code_sets_a_new_password_for_an_active_person() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let added = add(&w, &write, "Bo Li", "bo@example.com").await?;
    let first = text(&added.body, "/invitation/code")?.to_owned();
    let person = text(&added.body, "/person/id")?.to_owned();
    let done = accept(&w, &first, json!({"password": NEW_PASSWORD})).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);

    let reset = w
        .call(
            &write,
            "POST",
            &format!("{BASE}/{person}:reset-credentials"),
            None,
            None,
        )
        .await?;
    assert!(reset.status.is_success(), "{}", reset.body);
    let code = text(&reset.body, "/code")?.to_owned();
    let done = accept(&w, &code, json!({"password": "another good long password"})).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(done.body, json!({"state": "enrol"}));
    let (state, _, window, passwords) = person_row(&w, "bo@example.com").await?;
    assert_eq!((state.as_str(), window, passwords), ("active", true, 1));
    let records = accepts(&w).await?;
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[1].1,
        Some(json!({"purpose": "reset", "method": "password", "state": "enrol"}))
    );
    assert_eq!(
        accept(&w, &code, json!({"password": NEW_PASSWORD}))
            .await?
            .status,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

/// The link of a second-step reset ends with a password change, and so does an `enrol` session; a change refused for
/// a wrong current password leaves both.
#[tokio::test]
async fn a_password_change_ends_an_open_reset_link() -> TestResult {
    const CHANGED: &str = "another good long password";
    let w = World::new().await?;
    let write = w.session().await?;
    let added = add(&w, &write, "Bo Li", "bo@example.com").await?;
    let first = text(&added.body, "/invitation/code")?.to_owned();
    let person = text(&added.body, "/person/id")?.to_owned();
    let bo = person.parse::<PersonId>()?.as_uuid();
    let done = accept(&w, &first, json!({"password": NEW_PASSWORD})).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);

    let path = format!("{BASE}/{person}:reset-second-step");
    let reset = w.call(&write, "POST", &path, None, None).await?;
    assert_eq!(reset.status, StatusCode::OK, "{}", reset.body);
    let code = text(&reset.body, "/code")?.to_owned();
    let mut tx = w.db.store.organization(w.org).await?;
    let this = session::open(&mut tx, w.org, bo, Stage::Full, &Origin::default()).await?;
    session::open(&mut tx, w.org, bo, Stage::Enrol, &Origin::default()).await?;
    tx.commit().await?;

    let wrong = change(&w.db.store, w.org, bo, this.id, "not the password", CHANGED).await;
    assert!(
        matches!(wrong, Err(ChangeError::WrongPassword)),
        "{wrong:?}"
    );
    assert_eq!(read(&w, &code).await?.status, StatusCode::OK);
    assert_eq!(w.count(None, SESSIONS, bo).await?, 2);

    let changed = change(&w.db.store, w.org, bo, this.id, NEW_PASSWORD, CHANGED).await?;
    changed.tx.commit().await?;
    assert_eq!(read(&w, &code).await?.status, StatusCode::NOT_FOUND);
    for password in [NEW_PASSWORD, CHANGED] {
        let answer = accept(&w, &code, json!({ "password": password })).await?;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.body);
        assert!(answer.cookie.is_none());
    }
    assert_eq!(w.count(None, SESSIONS, bo).await?, 1, "this session stays");
    Ok(())
}

/// The session is gone before the change writes, as when a reset commits while the passwords are hashed: the password
/// and the reset's own link stay.
#[tokio::test]
async fn a_password_change_of_an_ended_session_changes_nothing() -> TestResult {
    const CHANGED: &str = "another good long password";
    let w = World::new().await?;
    let write = w.session().await?;
    let added = add(&w, &write, "Bo Li", "bo@example.com").await?;
    let first = text(&added.body, "/invitation/code")?.to_owned();
    let person = text(&added.body, "/person/id")?.to_owned();
    let bo = person.parse::<PersonId>()?.as_uuid();
    let done = accept(&w, &first, json!({"password": NEW_PASSWORD})).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    let mut tx = w.db.store.organization(w.org).await?;
    let gone = session::open(&mut tx, w.org, bo, Stage::Full, &Origin::default()).await?;
    tx.commit().await?;

    let path = format!("{BASE}/{person}:reset-second-step");
    let reset = w.call(&write, "POST", &path, None, None).await?;
    assert_eq!(reset.status, StatusCode::OK, "{}", reset.body);
    let code = text(&reset.body, "/code")?.to_owned();
    assert_eq!(w.count(None, SESSIONS, bo).await?, 0, "the reset ended it");

    let refused = change(&w.db.store, w.org, bo, gone.id, NEW_PASSWORD, CHANGED).await;
    assert!(
        matches!(refused, Err(ChangeError::SessionEnded)),
        "{refused:?}"
    );
    assert_eq!(read(&w, &code).await?.status, StatusCode::OK);
    // The old password is still the person's: a change from a live session takes it.
    let mut tx = w.db.store.organization(w.org).await?;
    let live = session::open(&mut tx, w.org, bo, Stage::Full, &Origin::default()).await?;
    tx.commit().await?;
    let changed = change(&w.db.store, w.org, bo, live.id, NEW_PASSWORD, CHANGED).await?;
    changed.tx.commit().await?;
    Ok(())
}

/// An unknown, a malformed and an expired code, and the code of a person deactivated since, answer alike; so does a
/// request without a password, which must not tell a live code from a dead one by its answer's shape.
#[tokio::test]
async fn a_code_that_is_not_live_answers_the_same_404_to_an_accept() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let added = add(&w, &write, "Bo Li", "bo@example.com").await?;
    let expired = text(&added.body, "/invitation/code")?.to_owned();
    w.exec(
        None,
        "UPDATE invitations SET expires_at = clock_timestamp() - interval '1 second' WHERE org_id = $1",
        &[w.org],
    )
    .await?;
    let added = add(&w, &write, "Cy Ma", "cy@example.com").await?;
    let gone = text(&added.body, "/invitation/code")?.to_owned();
    w.exec(
        None,
        "UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND email_key = 'cy@example.com'",
        &[w.org],
    )
    .await?;
    let org = krishiv_platform_types::OrgId::from_uuid(w.org).to_string();
    let unknown = format!(
        "kinv_{}_{}",
        org.strip_prefix("org_").ok_or("no prefix")?,
        "a".repeat(52)
    );
    for code in ["kinv_unknown", "nothing", &unknown, &expired, &gone] {
        for body in [json!({"password": NEW_PASSWORD}), json!({})] {
            let answer = accept(&w, code, body).await?;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.body);
            assert_eq!(class(&answer.body), class(&read(&w, code).await?.body));
            assert!(answer.cookie.is_none());
        }
    }
    assert!(accepts(&w).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn two_accepts_at_once_set_one_password() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let added = add(&w, &write, "Bo Li", "bo@example.com").await?;
    let code = text(&added.body, "/invitation/code")?.to_owned();
    let (one, two) = tokio::join!(
        accept(&w, &code, json!({"password": NEW_PASSWORD})),
        accept(&w, &code, json!({"password": "another good long password"})),
    );
    let mut statuses = [one?.status.as_u16(), two?.status.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 404]);
    assert_eq!(accepts(&w).await?.len(), 1);
    assert_eq!(person_row(&w, "bo@example.com").await?.3, 1);
    Ok(())
}

/// Counted apart from the page's reads, and before the code is looked up.
#[tokio::test]
async fn accepts_are_limited_per_client_address() -> TestResult {
    let window = Duration::from_secs(600);
    let w = World::limited(SignInLimits::new(
        Limit { tries: 2, window },
        Limit { tries: 100, window },
    ))
    .await?;
    let post = async |peer: &str| -> Result<StatusCode, Box<dyn Error>> {
        let request = Request::builder()
            .method("POST")
            .uri(format!("{INVITATIONS}/kinv_unknown:accept"))
            .extension(ConnectInfo(peer.parse::<SocketAddr>()?))
            .body(Body::empty())?;
        Ok(w.app.clone().oneshot(request).await?.status())
    };
    for _ in 0..2 {
        assert_eq!(post("192.0.2.7:40000").await?, StatusCode::NOT_FOUND);
    }
    assert_eq!(
        post("192.0.2.7:40001").await?,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(post("192.0.2.8:40000").await?, StatusCode::NOT_FOUND);
    Ok(())
}

/// Bo, who accepted an invitation with [`NEW_PASSWORD`], whose enrolment window is closed, and who then has an
/// authenticator app; Bo's principal id.
async fn bo_with_password_and_app(w: &World, write: &str) -> Result<Uuid, Box<dyn Error>> {
    let added = add(w, write, "Bo", "bo@example.com").await?;
    let code = text(&added.body, "/invitation/code")?;
    let done = accept(w, code, json!({"password": NEW_PASSWORD})).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    let mut tx = w.db.store.organization(w.org).await?;
    let bo: Uuid = sqlx::query_scalar(
        "SELECT id FROM principals WHERE org_id = $1 AND email_key = 'bo@example.com'",
    )
    .bind(w.org)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    for sql in [
        "UPDATE principals SET enrol_until = NULL WHERE org_id = $1 AND id = $2",
        "DELETE FROM sessions WHERE org_id = $1 AND principal_id = $2",
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
         VALUES ($1, gen_random_uuid(), $2, 'totp', uuid_send(gen_random_uuid()))",
    ] {
        w.exec(None, sql, &[w.org, bo]).await?;
    }
    Ok(bo)
}

#[tokio::test]
async fn a_second_step_reset_keeps_the_password_and_the_tokens() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let ws = w.workspace("sales").await?;
    let bo = bo_with_password_and_app(&w, &write).await?;
    w.exec(
        None,
        "INSERT INTO sessions (org_id, id, hash, principal_id, expires_at) \
         VALUES ($1, gen_random_uuid(), uuid_send(gen_random_uuid()), $2, now() + interval '1 hour')",
        &[w.org, bo],
    )
    .await?;
    w.token_of(bo, TokenKind::Personal, TokenScope::Read)
        .await?;
    w.token_of(bo, TokenKind::Cli, TokenScope::Read).await?;
    w.exec(
        Some(ws),
        "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at) \
         VALUES ($1, $2, gen_random_uuid()::text, $3, 'client', now() + interval '1 hour')",
        &[w.org, ws, bo],
    )
    .await?;
    w.exec(
        None,
        "INSERT INTO device_requests (org_id, id, device_hash, user_hash, client_name, expires_at, state, \
         principal_id, decided_at) VALUES ($1, gen_random_uuid(), sha256('d'), sha256('u'), 'cli', \
         now() + interval '10 minutes', 'approved', $2, now())",
        &[w.org, bo],
    )
    .await?;

    let path = format!("{BASE}/{}:reset-second-step", PersonId::from_uuid(bo));
    let reset = w.call(&write, "POST", &path, None, None).await?;
    assert_eq!(reset.status, StatusCode::OK, "{}", reset.body);
    let code = text(&reset.body, "/code")?.to_owned();
    let soon = "SELECT count(*) FROM invitations WHERE org_id = $1 AND principal_id = $2 AND kind = 'reset' \
                AND used_at IS NULL AND expires_at > now() + interval '23 hours' \
                AND expires_at <= now() + interval '24 hours'";
    assert_eq!(w.count(None, soon, bo).await?, 1, "good for 24 hours");
    assert_eq!(w.count(None, CREDENTIALS, bo).await?, 1, "the password");
    assert_eq!(w.count(None, SESSIONS, bo).await?, 0);
    let approved = "SELECT count(*) FROM device_requests WHERE org_id = $1 AND principal_id = $2 \
                    AND state = 'approved'";
    assert_eq!(w.count(None, approved, bo).await?, 0);
    assert_eq!(w.count(None, PERSONAL, bo).await?, 1);
    assert_eq!(w.count(None, CLI, bo).await?, 1);
    assert_eq!(w.count(Some(ws), MCP, bo).await?, 1);

    // The code alone does nothing, and a wrong password leaves it unused.
    let wrong = accept(&w, &code, json!({"password": "not the password at all"})).await?;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);
    let pending = read(&w, &code).await?;
    assert_eq!(pending.status, StatusCode::OK);
    assert_eq!(pending.body["keeps_password"], true, "{}", pending.body);
    let mut tx = w.db.store.organization(w.org).await?;
    let denied: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM org_audit_records WHERE action = 'person.accept' AND outcome = 'denied' \
         AND reason_class = 'wrong_password'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(denied, 1);

    let right = accept(&w, &code, json!({"password": NEW_PASSWORD})).await?;
    assert_eq!(right.status, StatusCode::OK, "{}", right.body);
    assert_eq!(right.body, json!({"state": "enrol"}));
    let (state, _, window, passwords) = person_row(&w, "bo@example.com").await?;
    assert_eq!((state.as_str(), window, passwords), ("active", true, 1));
    assert_eq!(read(&w, &code).await?.status, StatusCode::NOT_FOUND);
    Ok(())
}

/// A second-step code asks for the password, so it opens nothing where nobody signs in with one; the code of a full
/// reset still does.
#[tokio::test]
async fn a_second_step_code_opens_nothing_without_the_password() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let bo = bo_with_password_and_app(&w, &write).await?;
    let person = PersonId::from_uuid(bo);
    let path = format!("{BASE}/{person}:reset-second-step");
    let reset = w.call(&write, "POST", &path, None, None).await?;
    assert_eq!(reset.status, StatusCode::OK, "{}", reset.body);
    let code = text(&reset.body, "/code")?.to_owned();

    // Set beside the route, which uses the code up: the code is still live here.
    for methods in ["\"passkey_only\"", "\"oidc_only\""] {
        let mut tx = w.db.store.organization(w.org).await?;
        sqlx::query(
            "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', $2) \
             ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(w.org)
        .bind(methods)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        assert_eq!(read(&w, &code).await?.status, StatusCode::NOT_FOUND);
        for body in [json!({}), json!({"password": NEW_PASSWORD})] {
            let refused = accept(&w, &code, body).await?;
            assert_eq!(refused.status, StatusCode::NOT_FOUND, "{methods}");
        }
        assert_eq!(w.count(None, SESSIONS, bo).await?, 0, "{methods}");
    }

    w.exec(
        None,
        "UPDATE org_settings SET value = '\"passkey_only\"' WHERE org_id = $1 AND key = 'sign_in.methods'",
        &[w.org],
    )
    .await?;
    let path = format!("{BASE}/{person}:reset-credentials");
    let full = w.call(&write, "POST", &path, None, None).await?;
    assert!(full.status.is_success(), "{}", full.body);
    let code = text(&full.body, "/code")?.to_owned();
    assert_eq!(read(&w, &code).await?.status, StatusCode::OK);
    let done = accept(&w, &code, json!({})).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    Ok(())
}

#[tokio::test]
async fn a_second_step_reset_refuses_the_caller_others_and_a_person_without_a_password()
-> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let bo = bo_with_password_and_app(&w, &write).await?;
    let reset = |id: Uuid| format!("{BASE}/{}:reset-second-step", PersonId::from_uuid(id));

    let mut tx = w.db.store.organization(w.org).await?;
    let opened = session::open(&mut tx, w.org, bo, Stage::Full, &Origin::default()).await?;
    tx.commit().await?;
    let not_admin = w
        .call(opened.text.expose(), "POST", &reset(w.asha), None, None)
        .await?;
    assert_eq!(
        not_admin.status,
        StatusCode::FORBIDDEN,
        "{}",
        not_admin.body
    );

    let own = w.call(&write, "POST", &reset(w.asha), None, None).await?;
    assert_eq!(own.status, StatusCode::BAD_REQUEST, "{}", own.body);
    assert_eq!(class(&own.body), Some(RESET_SELF));

    let missing = w
        .call(&write, "POST", &reset(Uuid::new_v4()), None, None)
        .await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);

    w.exec(
        None,
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', '\"oidc_only\"') \
         ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
        &[w.org],
    )
    .await?;
    let oidc = w.call(&write, "POST", &reset(bo), None, None).await?;
    assert_eq!(oidc.status, StatusCode::CONFLICT, "{}", oidc.body);
    assert_eq!(class(&oidc.body), Some(RESET_OIDC_ONLY));
    w.exec(
        None,
        "UPDATE org_settings SET value = '\"passkey_only\"' WHERE org_id = $1 AND key = 'sign_in.methods'",
        &[w.org],
    )
    .await?;
    let passkeys = w.call(&write, "POST", &reset(bo), None, None).await?;
    assert_eq!(class(&passkeys.body), Some(RESET_NO_PASSWORD));
    assert!(
        passkeys
            .body
            .to_string()
            .contains("does not sign in with passwords"),
        "{}",
        passkeys.body
    );
    w.exec(
        None,
        "DELETE FROM org_settings WHERE org_id = $1 AND key = 'sign_in.methods'",
        &[w.org],
    )
    .await?;

    w.exec(
        None,
        "DELETE FROM credentials WHERE org_id = $1 AND principal_id = $2 AND kind = 'password'",
        &[w.org, bo],
    )
    .await?;
    let no_password = w.call(&write, "POST", &reset(bo), None, None).await?;
    assert_eq!(
        no_password.status,
        StatusCode::CONFLICT,
        "{}",
        no_password.body
    );
    assert_eq!(class(&no_password.body), Some(RESET_NO_PASSWORD));
    assert_eq!(w.count(None, CREDENTIALS, bo).await?, 1, "nothing changed");
    Ok(())
}

#[tokio::test]
async fn a_second_step_the_organization_no_longer_allows_does_not_sign_in() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let bo = bo_with_password_and_app(&w, &write).await?;
    let person = format!("{BASE}/{}", PersonId::from_uuid(bo));
    let password = || json!({"email": "bo@example.com", "password": NEW_PASSWORD});

    let before = w
        .call("", "POST", "/api/v1/auth/password", None, Some(password()))
        .await?;
    assert_eq!(before.status, StatusCode::OK, "{}", before.body);
    assert_eq!(text(&before.body, "/state")?, "second_step");

    w.exec(
        None,
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.second_steps', '[\"passkey\"]') \
         ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
        &[w.org],
    )
    .await?;
    let after = w
        .call("", "POST", "/api/v1/auth/password", None, Some(password()))
        .await?;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED, "{}", after.body);
    let shown = w.call(&write, "GET", &person, None, None).await?;
    assert_eq!(
        shown.body.pointer("/needs_reset"),
        Some(&json!(true)),
        "{}",
        shown.body
    );
    Ok(())
}

/// The method changes and is not committed yet when an admin asks for a reset of the second step: the reset waits, reads
/// the new method and makes no link for the old one.
#[tokio::test]
async fn a_reset_waits_for_a_change_of_the_sign_in_method() -> TestResult {
    let w = World::new().await?;
    let write = w.session().await?;
    let bo = bo_with_password_and_app(&w, &write).await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await?;
    ways_in::lock_admins(&mut tx, w.org).await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', '\"passkey_only\"')",
    )
    .bind(w.org)
    .execute(&mut *tx)
    .await?;

    let path = format!("{BASE}/{}:reset-second-step", PersonId::from_uuid(bo));
    let (reset, ()) = tokio::try_join!(w.call(&write, "POST", &path, None, None), async {
        let mut admin = w.db.connect_admin().await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let waits: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid)))",
            )
            .bind(holder)
            .fetch_one(&mut admin)
            .await?;
            if waits {
                break;
            }
            if tokio::time::Instant::now() > deadline {
                return Err("the reset did not wait within 10 s".into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tx.commit().await?;
        Ok(())
    })?;
    assert_eq!(reset.status, StatusCode::CONFLICT, "{}", reset.body);
    assert_eq!(class(&reset.body), Some(RESET_NO_PASSWORD));
    let links = "SELECT count(*) FROM invitations \
                 WHERE org_id = $1 AND principal_id = $2 AND kind = 'reset'";
    assert_eq!(w.count(None, links, bo).await?, 0);
    Ok(())
}
