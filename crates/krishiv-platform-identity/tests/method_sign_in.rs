// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A sign-in through a provider of an added method over HTTP, by redirect and by a posted form: what the sign-in page
//! is offered, `:begin`'s cookie, the bind and session of a good answer, and each answer the callback refuses. The
//! method is a test's: its provider "signs" nothing, so only what holds for every method is under test. Needs
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::collections::BTreeSet;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit as _, Mac as _};
use jiff::Timestamp;
use krishiv_platform_api::{ApiRouter, ErrorLine, ErrorLog, FrameConfig, Listener, RouteTable};
use krishiv_platform_identity::provider_sign_in::{NOT_ADDED, START_AGAIN, UNAVAILABLE};
use krishiv_platform_identity::routes::{self, AuthApi};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::sign_in_method::{
    Answer, BeginRequest, FinishRequest, MAX_SUBJECT_BYTES, MethodError, MethodFuture,
    ProvenIdentity, SignInMethod,
};
use krishiv_platform_identity::sign_in_provider::{
    self, NewSignInProvider, SignInProviderPatch, subject_issuer,
};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{OrgId, PersonId, PlatformId as _, SignInProviderId};
use serde_json::{Value, json};
use sha2::Sha256;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const ISSUER: &str = "urn:acme:idp";
const COOKIE: &str = "__Host-krishiv_sign_in";

/// A method whose provider answers in the field `answer` with the JSON of an [`Assertion`].
#[derive(Debug)]
struct Test {
    name: &'static str,
    answer: Answer,
    address: Mutex<Result<&'static str, MethodError>>,
    used: Mutex<BTreeSet<String>>,
    /// The provider, callback and verifier of each `begin` and `finish`.
    given: Mutex<Vec<[String; 3]>>,
}

/// What the test's provider says.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Assertion {
    id: String,
    subject: String,
    email: Option<String>,
    verified: Option<bool>,
    reference: String,
}

impl Test {
    fn new(name: &'static str, answer: Answer) -> Arc<Self> {
        Arc::new(Self {
            name,
            answer,
            address: Mutex::new(Ok("https://idp.example.com/sso")),
            used: Mutex::default(),
            given: Mutex::default(),
        })
    }

    fn give(
        &self,
        provider: SignInProviderId,
        callback: &str,
        verifier: &str,
    ) -> Result<(), MethodError> {
        let mut given = self.given.lock().map_err(|_| MethodError::Failed("lock"))?;
        given.push([provider.to_string(), callback.into(), verifier.into()]);
        Ok(())
    }

    fn check(&self, request: &FinishRequest<'_>) -> Result<ProvenIdentity, MethodError> {
        if request.field("error").is_some() {
            return Err(MethodError::Declined);
        }
        if request.field("down").is_some() {
            return Err(MethodError::Unreachable("no key set"));
        }
        let answer = request
            .field("answer")
            .ok_or(MethodError::Refused("no answer"))?;
        let said: Assertion =
            serde_json::from_str(answer).map_err(|_| MethodError::Refused("no assertion"))?;
        let mut used = self.used.lock().map_err(|_| MethodError::Failed("lock"))?;
        if !used.insert(said.id) {
            return Err(MethodError::Used);
        }
        Ok(ProvenIdentity {
            subject: said.subject,
            email: said.email,
            email_verified: said.verified,
            reference: said.reference,
        })
    }
}

impl SignInMethod for Test {
    fn name(&self) -> &'static str {
        self.name
    }

    fn answer(&self) -> Answer {
        self.answer
    }

    fn begin<'a>(&'a self, request: &'a BeginRequest<'a>) -> MethodFuture<'a, String> {
        Box::pin(async move {
            assert_eq!(request.verifier.len(), 43);
            self.give(request.provider.id, request.callback, request.verifier)?;
            let address = *self
                .address
                .lock()
                .map_err(|_| MethodError::Failed("lock"))?;
            Ok(format!(
                "{}?reference={}&to={}",
                address?, request.reference, request.callback
            ))
        })
    }

    fn finish<'a>(&'a self, request: &'a FinishRequest<'a>) -> MethodFuture<'a, ProvenIdentity> {
        Box::pin(async move {
            self.give(request.provider.id, request.callback, request.verifier)?;
            self.check(request)
        })
    }
}

struct World {
    db: TestDb,
    app: Router,
    /// The method that answers by redirect.
    redirect: Arc<Test>,
    /// The method that answers with a form.
    form: Arc<Test>,
    org: Uuid,
    /// The frame's logged causes.
    lines: Arc<Mutex<Vec<ErrorLine>>>,
    /// The calls sent, each from an address of its own: the refusals of one address are recorded ten times a minute.
    sent: AtomicU8,
}

struct Got {
    status: StatusCode,
    cookies: Vec<String>,
    body: Value,
    location: Option<String>,
}

/// A begun sign-in.
struct Begun {
    reference: String,
    /// The cookie's value.
    cookie: String,
    /// The whole `Set-Cookie`.
    set_cookie: String,
}

impl Begun {
    /// A good answer of the provider to it, about Bo.
    fn assertion(&self) -> Assertion {
        Assertion {
            id: Uuid::new_v4().to_string(),
            subject: "sub-bo".to_owned(),
            email: Some("Bo@example.com".to_owned()),
            verified: Some(true),
            reference: self.reference.clone(),
        }
    }
}

/// `name=value` as a query or a form sends it.
fn encoded(name: &str, value: &str) -> String {
    let value: String = value.bytes().map(|b| format!("%{b:02X}")).collect();
    format!("{name}={value}")
}

fn answer(said: &Assertion) -> Result<String, Box<dyn Error>> {
    Ok(encoded("answer", &serde_json::to_string(said)?))
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let redirect = Test::new("redirect", Answer::Query);
        let form = Test::new("form", Answer::Form);
        let store = db
            .store
            .clone()
            .with_sign_in_methods(&["redirect", "form"])?;
        let lines: Arc<Mutex<Vec<ErrorLine>>> = Arc::default();
        let kept = Arc::clone(&lines);
        let table =
            RouteTable::new(routes::entries()).map_err(|p| format!("the table is valid: {p:?}"))?;
        let app = routes::mount(ApiRouter::<AuthApi>::new(table, Listener::Public))?.finish(
            AuthApi::new(store, "krishiv.example.com", "0.1.0")
                .with_sign_in_methods(vec![Arc::clone(&redirect) as _, Arc::clone(&form) as _])
                .with_clock(Arc::new(ManualClock::at(Timestamp::now()))),
            FrameConfig {
                error_log: ErrorLog::new(move |line| {
                    if let Ok(mut lines) = kept.lock() {
                        lines.push(line.clone());
                    }
                }),
                ..FrameConfig::default()
            },
        )?;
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
        let org = made.org_id;
        made.tx.commit().await?;
        Ok(Self {
            db,
            app,
            redirect,
            form,
            org,
            lines,
            sent: AtomicU8::new(0),
        })
    }

    async fn provider(&self, method: &str, name: &str) -> Result<SignInProviderId, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let new = NewSignInProvider {
            method,
            issuer: &format!("{ISSUER}:{name}"),
            name,
            owns_email_domains: false,
        };
        let made = sign_in_provider::create(&mut tx, self.org, &new).await??;
        tx.commit().await?;
        Ok(made.id)
    }

    async fn disable(&self, provider: SignInProviderId) -> TestResult {
        let mut tx = self.db.store.organization(self.org).await?;
        let patch = SignInProviderPatch {
            enabled: Some(false),
            ..SignInProviderPatch::default()
        };
        let any = Default::default();
        sign_in_provider::update(&mut tx, self.org, provider, &any, &patch).await??;
        tx.commit().await?;
        Ok(())
    }

    /// A `pending` person with a live invitation, and its code.
    async fn pending(&self, name: &str, email: &str) -> Result<(Uuid, String), Box<dyn Error>> {
        let id = Uuid::new_v4();
        let text = OrgId::from_uuid(self.org).to_string();
        let code = format!(
            "kinv_{}_{}",
            text.strip_prefix("org_").ok_or("no prefix")?,
            "a".repeat(52)
        );
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, 'person', $3, lower($3), $4, lower($4), 'pending')",
        )
        .bind(self.org)
        .bind(id)
        .bind(name)
        .bind(email)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO invitations (org_id, hash, kind, principal_id, invited_by, expires_at) \
             VALUES ($1, $2, 'invite', $3, $3, now() + interval '7 days')",
        )
        .bind(self.org)
        .bind(krishiv_platform_identity::invitation::hash(&code).as_slice())
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((id, code))
    }

    async fn send(
        &self,
        request: axum::http::request::Builder,
        body: String,
    ) -> Result<Got, Box<dyn Error>> {
        let last = self.sent.fetch_add(1, Ordering::Relaxed);
        let request = request
            .extension(ConnectInfo(SocketAddr::from(([203, 0, 113, last], 50_000))))
            .body(Body::from(body))?;
        let response = self.app.clone().oneshot(request).await?;
        let texts = |name| -> Result<Vec<String>, Box<dyn Error>> {
            let values = response.headers().get_all(name).iter();
            Ok(values
                .map(|v| v.to_str().map(str::to_owned))
                .collect::<Result<_, _>>()?)
        };
        let status = response.status();
        let cookies = texts(header::SET_COOKIE)?;
        let location = texts(header::LOCATION)?.pop();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok(Got {
            status,
            cookies,
            body: if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes)?
            },
            location,
        })
    }

    /// A `:begin` with a JSON body.
    async fn begin(&self, provider: &str, body: Value) -> Result<Got, Box<dyn Error>> {
        let request = Request::post(format!("/api/v1/auth/providers/{provider}:begin"))
            .header(header::CONTENT_TYPE, "application/json");
        self.send(request, body.to_string()).await
    }

    async fn begun(
        &self,
        provider: SignInProviderId,
        body: Value,
    ) -> Result<Begun, Box<dyn Error>> {
        let got = self.begin(&provider.to_string(), body).await?;
        assert_eq!(got.status, StatusCode::OK, "{}", got.body);
        Self::read(provider, &got)
    }

    fn read(provider: SignInProviderId, got: &Got) -> Result<Begun, Box<dyn Error>> {
        let url = got.body["authorization_url"].as_str().ok_or("no address")?;
        let rest = url
            .strip_prefix("https://idp.example.com/sso?reference=")
            .ok_or("not the method's address")?;
        let (reference, to) = rest.split_once("&to=").ok_or("no callback")?;
        assert_eq!(
            to,
            format!("https://krishiv.example.com/api/v1/auth/providers/{provider}/callback")
        );
        let [set_cookie] = got.cookies.as_slice() else {
            return Err(format!("one cookie, not {:?}", got.cookies).into());
        };
        let cookie = set_cookie
            .strip_prefix(COOKIE)
            .and_then(|c| c.strip_prefix('='))
            .and_then(|c| c.split(';').next())
            .ok_or("no cookie")?;
        Ok(Begun {
            reference: reference.to_owned(),
            cookie: cookie.to_owned(),
            set_cookie: set_cookie.clone(),
        })
    }

    /// The provider's answer, by redirect or as a form of the provider's own page.
    async fn callback(
        &self,
        by: Answer,
        provider: SignInProviderId,
        fields: &str,
        cookie: Option<&str>,
    ) -> Result<Got, Box<dyn Error>> {
        let path = format!("/api/v1/auth/providers/{provider}/callback");
        let (request, body) = match by {
            Answer::Query => (Request::get(format!("{path}?{fields}")), String::new()),
            Answer::Form => (
                Request::post(path)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header(header::ORIGIN, "https://idp.example.com"),
                fields.to_owned(),
            ),
        };
        let request = match cookie {
            Some(cookie) => request.header(header::COOKIE, format!("other=1; {COOKIE}={cookie}")),
            None => request,
        };
        self.send(request, body).await
    }

    /// The `session.sign_in` records after the `skip` first: outcome, reason, principal, details.
    async fn records(&self, skip: i64) -> Result<Vec<Record>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_as(
            "SELECT outcome, reason_class, principal_id, details FROM org_audit_records \
             WHERE action = 'session.sign_in' ORDER BY at, id OFFSET $1",
        )
        .bind(skip)
        .fetch_all(&mut admin)
        .await?)
    }

    /// `cookie` with its claims changed and signed again with the install's key.
    async fn signed_again(
        &self,
        cookie: &str,
        change: impl FnOnce(&mut Value),
    ) -> Result<String, Box<dyn Error>> {
        let [version, payload, _] = cookie.split('.').collect::<Vec<_>>()[..] else {
            return Err("not three parts".into());
        };
        let mut claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?;
        change(&mut claims);
        let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
        let key = self.db.store.oidc_state_key().await?.ok_or("no key")?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&key)?;
        mac.update(b"krishiv.sign_in.state.v1\0");
        mac.update(payload.as_bytes());
        let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        Ok(format!("{version}.{payload}.{tag}"))
    }
}

type Record = (String, Option<String>, Option<String>, Option<Value>);

fn session(got: &Got) -> bool {
    got.cookies.iter().any(|c| c.contains("krishiv_session="))
}

fn cleared(got: &Got) -> bool {
    let empty = format!("{COOKIE}=;");
    let mut cookies = got.cookies.iter();
    cookies.any(|c| c.starts_with(&empty) && c.ends_with("Max-Age=0"))
}

const FLAVOURS: [(&str, Answer, &str); 2] = [
    ("redirect", Answer::Query, "SameSite=Lax"),
    ("form", Answer::Form, "SameSite=None"),
];

#[tokio::test]
async fn the_sign_in_page_is_offered_the_providers_this_build_can_use() -> TestResult {
    let world = World::new().await?;
    let two = world.provider("form", "Two").await?;
    let one = world.provider("redirect", "One").await?;
    let off = world.provider("redirect", "Off").await?;
    world.disable(off).await?;
    let gone = world.provider("gone", "Unknown").await?;
    let got = world
        .send(Request::get("/api/v1/auth/methods"), String::new())
        .await?;
    assert_eq!(
        got.body["providers"],
        json!([
            {"id": one.to_string(), "name": "One", "method": "redirect"},
            {"id": two.to_string(), "name": "Two", "method": "form"},
        ])
    );
    assert_eq!(got.body["oidc"], json!([]));
    for absent in [
        off.to_string(),
        gone.to_string(),
        SignInProviderId::from_uuid(Uuid::new_v4()).to_string(),
        "x".to_owned(),
    ] {
        let got = world.begin(&absent, json!({})).await?;
        assert_eq!(got.status, StatusCode::NOT_FOUND, "{absent}");
        assert!(got.cookies.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn a_person_signs_in_by_redirect_and_by_form() -> TestResult {
    for (method, by, same_site) in FLAVOURS {
        let world = World::new().await?;
        let provider = world.provider(method, "One").await?;
        let (bo, _) = world.pending("Bo Lee", "bo@example.com").await?;

        let begun = world.begun(provider, json!({"next": "/w/default"})).await?;
        for part in [
            "; Path=/;",
            "; HttpOnly;",
            "; Secure;",
            same_site,
            "Max-Age=600",
        ] {
            assert!(begun.set_cookie.contains(part), "{}", begun.set_cookie);
        }
        assert!(!begun.set_cookie.contains("Domain"));
        // The browser does not learn the reference from its cookie, nor the provider the cookie.
        let payload = begun.cookie.split('.').nth(1).ok_or("no payload")?;
        let claims = String::from_utf8(URL_SAFE_NO_PAD.decode(payload)?)?;
        assert!(!claims.contains(&begun.reference));

        let fields = answer(&begun.assertion())?;
        let done = world
            .callback(by, provider, &fields, Some(&begun.cookie))
            .await?;
        assert_eq!(done.status, StatusCode::SEE_OTHER, "{}", done.body);
        assert_eq!(done.location.as_deref(), Some("/w/default"));
        assert!(session(&done) && cleared(&done), "{:?}", done.cookies);

        let mut admin = world.db.connect_admin().await?;
        let (state, issuer, subject): (String, String, String) = sqlx::query_as(
            "SELECT p.state, s.issuer, s.subject FROM principals p \
             JOIN oidc_subjects s ON s.org_id = p.org_id AND s.principal_id = p.id WHERE p.id = $1",
        )
        .bind(bo)
        .fetch_one(&mut admin)
        .await?;
        assert_eq!(state, "active");
        assert_eq!(issuer, subject_issuer(method, &format!("{ISSUER}:One")));
        assert_eq!(subject, "sub-bo");

        // The method finishes with what it began with.
        let used = match by {
            Answer::Query => &world.redirect,
            Answer::Form => &world.form,
        };
        let given = used.given.lock().map_err(|_| "lock")?.clone();
        let [began, finished] = given.as_slice() else {
            return Err(format!("one begin and one finish, not {}", given.len()).into());
        };
        assert_eq!(began, finished);

        // The same person again, by the subject alone.
        let again = world.begun(provider, json!({})).await?;
        let said = Assertion {
            email: None,
            verified: None,
            ..again.assertion()
        };
        let done = world
            .callback(by, provider, &answer(&said)?, Some(&again.cookie))
            .await?;
        assert_eq!(done.location.as_deref(), Some("/"));
        assert!(session(&done));
        let person = Some(PersonId::from_uuid(bo).to_string());
        let signed_in = |bound: &str| {
            let details = json!({"method": method, "state": "signed_in", "bound": bound});
            ("allowed".to_owned(), None, person.clone(), Some(details))
        };
        assert_eq!(
            world.records(0).await?,
            [signed_in("true"), signed_in("false")]
        );
        let begins: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT object_kind, object_id, object_name FROM org_audit_records \
             WHERE action = 'session.oidc_begin'",
        )
        .fetch_all(&mut admin)
        .await?;
        let named = (
            "sign_in_provider".to_owned(),
            provider.to_string(),
            "One".to_owned(),
        );
        assert_eq!(begins, [named.clone(), named]);
    }
    Ok(())
}

/// One refused callback: what it sends, and the record's reason and the page it leads to.
struct Case {
    by: Answer,
    provider: SignInProviderId,
    fields: String,
    cookie: Option<String>,
    reason: &'static str,
    page: &'static str,
}

#[tokio::test]
async fn an_answer_that_is_not_to_this_browsers_sign_in_signs_nobody_in() -> TestResult {
    for (method, by, _) in FLAVOURS {
        let world = World::new().await?;
        let provider = world.provider(method, "One").await?;
        let other = world.provider(method, "Two").await?;
        let off = world.provider(method, "Off").await?;
        world.pending("Bo Lee", "bo@example.com").await?;
        let begun = world.begun(provider, json!({})).await?;
        let browser_two = world.begun(provider, json!({})).await?;
        let to_off = world.begun(off, json!({})).await?;
        world.disable(off).await?;
        let good = begun.assertion();
        let own = Some(begun.cookie.clone());
        let case = |fields: String, cookie: Option<String>, reason: &'static str| Case {
            by,
            provider,
            fields,
            cookie,
            reason,
            page: START_AGAIN,
        };
        let said = |change: fn(&mut Assertion)| {
            let mut said = begun.assertion();
            change(&mut said);
            answer(&said)
        };
        let resigned = async |change: fn(&mut Value)| -> Result<_, Box<dyn Error>> {
            Ok(Some(world.signed_again(&begun.cookie, change).await?))
        };
        // Unchanged claims signed again pass the cookie's checks, so the changed ones below fail for their change.
        let same = resigned(|_| {}).await?;
        let mut changed = begun.cookie.clone();
        changed.pop();
        let mut cases = vec![
            case(answer(&good)?, None, "cookie_mismatch"),
            case(answer(&good)?, Some(String::new()), "cookie_mismatch"),
            case(answer(&good)?, Some(changed), "state_invalid"),
            case(answer(&good)?, Some("x".to_owned()), "state_invalid"),
            case(
                answer(&good)?,
                resigned(|c| c["e"] = json!(Timestamp::now().as_second())).await?,
                "state_invalid",
            ),
            case(
                answer(&good)?,
                resigned(|c| c["o"] = json!(Uuid::nil())).await?,
                "state_organization",
            ),
            case(
                answer(&good)?,
                resigned(|c| c["x"] = json!("//evil.example")).await?,
                "next_refused",
            ),
            // The answer to the first browser's sign-in, posted by the second browser.
            case(
                answer(&good)?,
                Some(browser_two.cookie.clone()),
                "reference_mismatch",
            ),
            case(
                said(|a| a.reference.clear())?,
                own.clone(),
                "reference_mismatch",
            ),
            case(encoded("error", "denied"), own.clone(), "provider_error"),
            case(String::new(), same, "answer_refused"),
            case(
                format!("{}&{}", answer(&good)?, answer(&good)?),
                own.clone(),
                "answer_refused",
            ),
            case(said(|a| a.subject.clear())?, own.clone(), "answer_refused"),
            case(
                said(|a| a.subject = "s".repeat(MAX_SUBJECT_BYTES + 1))?,
                own.clone(),
                "answer_refused",
            ),
            case(
                said(|a| a.subject.push('\0'))?,
                own.clone(),
                "answer_refused",
            ),
            case(
                said(|a| a.email = Some("bo@example.com\n".to_owned()))?,
                own.clone(),
                "answer_refused",
            ),
            Case {
                page: NOT_ADDED,
                ..case(
                    said(|a| a.verified = Some(false))?,
                    own.clone(),
                    "not_added",
                )
            },
            Case {
                page: UNAVAILABLE,
                ..case(encoded("down", "1"), own.clone(), "provider_unreachable")
            },
            Case {
                provider: other,
                ..case(answer(&good)?, own.clone(), "state_provider")
            },
            Case {
                provider: off,
                ..case(
                    answer(&to_off.assertion())?,
                    Some(to_off.cookie.clone()),
                    "provider_disabled",
                )
            },
        ];
        let by_other = match by {
            Answer::Query => Answer::Form,
            Answer::Form => Answer::Query,
        };
        cases.push(Case {
            by: by_other,
            ..case(answer(&good)?, own.clone(), "answer_by_other_verb")
        });
        for (at, case) in cases.into_iter().enumerate() {
            let what = format!("{method} {at} {}", case.reason);
            let got = world
                .callback(case.by, case.provider, &case.fields, case.cookie.as_deref())
                .await?;
            assert_eq!(got.status, StatusCode::SEE_OTHER, "{what}: {}", got.body);
            assert_eq!(got.location.as_deref(), Some(case.page), "{what}");
            assert!(!session(&got), "{what}: a session");
            assert!(cleared(&got), "{what}: {:?}", got.cookies);
            let records = world.records(i64::try_from(at)?).await?;
            let [(outcome, reason, ..)] = records.as_slice() else {
                return Err(format!("{what}: one record, not {records:?}").into());
            };
            assert_ne!(outcome, "allowed", "{what}");
            assert_eq!(reason.as_deref(), Some(case.reason), "{what}");
        }

        // The browser's own answer passes once, although it still sends the cookie.
        let good = begun.assertion();
        let done = world
            .callback(by, provider, &answer(&good)?, own.as_deref())
            .await?;
        assert!(session(&done), "{method}: {:?}", done.location);
        let twice = world
            .callback(by, provider, &answer(&good)?, own.as_deref())
            .await?;
        assert_eq!(twice.location.as_deref(), Some(START_AGAIN));
        assert!(!session(&twice));
        let last = world.records(0).await?.pop().ok_or("no record")?;
        assert_eq!(last.1.as_deref(), Some("answer_used"));
        let lines = world.lines.lock().map_err(|e| e.to_string())?;
        let lines = format!("{lines:?}");
        assert!(lines.contains("the sign-in method: no answer"), "{lines}");
        assert!(!lines.contains(&begun.reference) && !lines.contains("sub-bo"));
    }
    Ok(())
}

#[tokio::test]
async fn another_site_reaches_the_callback_only() -> TestResult {
    let world = World::new().await?;
    let provider = world.provider("form", "One").await?;
    let begun = world.begun(provider, json!({})).await?;
    for path in [
        format!("/api/v1/auth/providers/{provider}:begin"),
        "/api/v1/auth/sign-out".to_owned(),
        "/api/v1/auth/password".to_owned(),
    ] {
        let request = Request::post(&path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ORIGIN, "https://idp.example.com")
            .header(header::COOKIE, format!("{COOKIE}={}", begun.cookie));
        let got = world.send(request, String::new()).await?;
        assert_eq!(got.status, StatusCode::FORBIDDEN, "{path}: {}", got.body);
    }
    Ok(())
}

#[tokio::test]
async fn a_begin_that_the_method_cannot_answer_sets_no_cookie() -> TestResult {
    let world = World::new().await?;
    let provider = world.provider("redirect", "One").await?;
    for (address, status) in [
        (
            Err(MethodError::Unreachable("no metadata")),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            Err(MethodError::Refused("no certificate")),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            Ok("http://idp.example.com/sso"),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            Err(MethodError::Failed("a query")),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ] {
        *world.redirect.address.lock().map_err(|e| e.to_string())? = address;
        let got = world.begin(&provider.to_string(), json!({})).await?;
        assert_eq!(got.status, status, "{address:?}: {}", got.body);
        assert!(got.cookies.is_empty());
    }
    *world.redirect.address.lock().map_err(|e| e.to_string())? = Ok("https://idp.example.com/sso");
    // The second is short enough, but not as JSON in a cookie.
    for next in [
        "//evil.example".to_owned(),
        format!("/{}", "\"".repeat(2_000)),
    ] {
        let got = world
            .begin(&provider.to_string(), json!({"next": next}))
            .await?;
        assert_eq!(got.status, StatusCode::BAD_REQUEST, "{}", got.body);
    }
    // The longest `next` fits the cookie of a browser.
    let longest = format!("/{}", "n".repeat(2_047));
    let begun = world.begun(provider, json!({"next": longest})).await?;
    assert!(
        begun.set_cookie.len() <= 4_096,
        "{}",
        begun.set_cookie.len()
    );
    Ok(())
}

/// Under `oidc_only` an invited person without an OpenID Connect provider goes to the first added one.
#[tokio::test]
async fn an_invitation_sends_the_person_to_the_provider() -> TestResult {
    let world = World::new().await?;
    let mut admin = world.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', '\"oidc_only\"')",
    )
    .bind(world.org)
    .execute(&mut admin)
    .await?;
    let (_, code) = world.pending("Bo Lee", "bo@example.com").await?;
    let uri = format!("/api/v1/auth/invitations/{code}:accept");
    let none = world.send(Request::post(&uri), String::new()).await?;
    assert_eq!(none.status, StatusCode::SERVICE_UNAVAILABLE);

    let provider = world.provider("form", "One").await?;
    let got = world.send(Request::post(&uri), String::new()).await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    let begun = World::read(provider, &got)?;
    let details: Vec<Value> =
        sqlx::query_scalar("SELECT details FROM org_audit_records WHERE action = 'person.accept'")
            .fetch_all(&mut admin)
            .await?;
    assert_eq!(
        details,
        [json!({"purpose": "invite", "method": "form", "state": "redirect"})]
    );
    let fields = answer(&begun.assertion())?;
    let done = world
        .callback(Answer::Form, provider, &fields, Some(&begun.cookie))
        .await?;
    assert!(session(&done), "{:?}", done.location);
    Ok(())
}
