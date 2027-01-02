// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! OIDC sign-in against a real Keycloak (section 8 "OIDC"): the platform's own client does the discovery, the code
//! exchange and the ID token's check, and a small browser fills in Keycloak's login form.
//!
//! Needs `KRISHIV_PLATFORM_TEST_KEYCLOAK_URL` (`http://127.0.0.1:<port>`) and
//! `KRISHIV_PLATFORM_TEST_KEYCLOAK_PASSWORD` (its `admin` user's), as `.github/actions/test-services` starts one,
//! with `KC_HOSTNAME=https://keycloak.test`: the platform takes `https` issuers only, so Keycloak names itself that
//! and the test's client carries the requests to the container over plain HTTP. **A missing Keycloak is a failure,
//! never a skip.** Each test has its own realm.

use std::collections::BTreeMap;

use axum::http::{HeaderMap, HeaderValue, Method};
use krishiv_platform_identity::oidc_client::{Fetch, FetchFuture, OutboundOidcClient};
use krishiv_platform_identity::secret_ref::{SecretFuture, SecretSource};
use krishiv_platform_outbound::client::tls_config;
use krishiv_platform_outbound::resolve::ResolveFuture;
use krishiv_platform_outbound::{
    Client, Dial, DialFuture, Http, Limits, Request as Outgoing, Resolve, Response, Rules,
};
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{OrgId, Secret};
use tokio::net::TcpStream;
use url::form_urlencoded;

use super::*;

const URL_VAR: &str = "KRISHIV_PLATFORM_TEST_KEYCLOAK_URL";
const PASSWORD_VAR: &str = "KRISHIV_PLATFORM_TEST_KEYCLOAK_PASSWORD";

/// The address Keycloak calls itself by (`KC_HOSTNAME`).
const NAMED: &str = "https://keycloak.test";
const CLIENT_SECRET: &str = "the-console-client-secret";
const USER_PASSWORD: &str = "a keycloak password";

/// Every name resolves to a public address (a documentation range is refused, as loopback is), and every
/// connection goes to the container.
#[derive(Debug, Clone, Copy)]
struct Container(SocketAddr);

impl Resolve for Container {
    fn resolve<'a>(&'a self, _host: &'a str, port: u16) -> ResolveFuture<'a> {
        Box::pin(async move { Ok(vec![SocketAddr::from(([8, 8, 8, 8], port))]) })
    }
}

impl Dial for Container {
    fn dial(&self, _addr: SocketAddr) -> DialFuture<'_> {
        Box::pin(TcpStream::connect(self.0))
    }
}

/// Carries requests for [`NAMED`] to the container.
#[derive(Debug, Clone)]
struct Carrier(Client);

impl Fetch for Carrier {
    fn fetch(&self, mut request: Outgoing) -> FetchFuture<'_> {
        if let Some(path) = request.url.strip_prefix(NAMED) {
            request.url = format!("http://keycloak.test{path}");
        }
        Box::pin(async move { self.0.send(&request).await })
    }
}

/// The client secret of every provider.
#[derive(Debug)]
struct OneSecret;

impl SecretSource for OneSecret {
    fn read<'a>(&'a self, _org: OrgId, _reference: &'a str) -> SecretFuture<'a> {
        Box::pin(async { Ok(Secret::new(CLIENT_SECRET.to_owned())) })
    }
}

/// A realm of the test's own on the shared Keycloak.
struct Realm {
    carrier: Carrier,
    name: String,
    token: String,
}

fn form(pairs: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

fn var(name: &str) -> Result<String, Box<dyn Error>> {
    std::env::var(name).map_err(|_| {
        format!("{name} is not set: these tests need a Keycloak (see the module)").into()
    })
}

impl Realm {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let address = var(URL_VAR)?;
        let container = Container(
            address
                .trim_end_matches('/')
                .strip_prefix("http://")
                .ok_or("the Keycloak address is not http://<ip>:<port>")?
                .parse()?,
        );
        let carrier = Carrier(Client::with_parts(
            Rules {
                http: Http::Always,
                ..Rules::default()
            },
            Limits {
                deadline: Duration::from_secs(60),
                ..Limits::default()
            },
            Arc::new(container),
            Arc::new(container),
            tls_config(rustls::RootCertStore::empty())?,
        ));
        let mut realm = Self {
            carrier,
            name: format!("krishiv-{}", Uuid::new_v4().simple()),
            token: String::new(),
        };
        let password = var(PASSWORD_VAR)?;
        let answer = realm
            .send(
                Method::POST,
                &format!("{NAMED}/realms/master/protocol/openid-connect/token"),
                &[("content-type", "application/x-www-form-urlencoded")],
                form(&[
                    ("grant_type", "password"),
                    ("client_id", "admin-cli"),
                    ("username", "admin"),
                    ("password", &password),
                ]),
            )
            .await?;
        if !answer.status.is_success() {
            return Err(format!("the admin's sign-in answered {}", answer.status).into());
        }
        let token: Value = serde_json::from_slice(&answer.body)?;
        realm.token = token["access_token"]
            .as_str()
            .ok_or("no access_token")?
            .to_owned();
        // Two users may have one address: a second subject with the same email (F 19).
        realm
            .create(
                "/admin/realms",
                &json!({
                    "realm": realm.name,
                    "enabled": true,
                    "sslRequired": "none",
                    "loginWithEmailAllowed": false,
                    "duplicateEmailsAllowed": true,
                }),
            )
            .await?;
        realm
            .create(
                &format!("/admin/realms/{}/clients", realm.name),
                &json!({
                    "clientId": "krishiv/console",
                    "protocol": "openid-connect",
                    "publicClient": false,
                    "secret": CLIENT_SECRET,
                    "standardFlowEnabled": true,
                    "redirectUris": ["https://krishiv.example.com/*"],
                    "attributes": {"pkce.code.challenge.method": "S256"},
                }),
            )
            .await?;
        Ok(realm)
    }

    fn issuer(&self) -> String {
        format!("{NAMED}/realms/{}", self.name)
    }

    async fn send(
        &self,
        method: Method,
        url: &str,
        headers: &[(&'static str, &str)],
        body: String,
    ) -> Result<Response, Box<dyn Error>> {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.insert(*name, HeaderValue::from_str(value)?);
        }
        Ok(self
            .carrier
            .fetch(Outgoing {
                method,
                url: url.to_owned(),
                headers: map,
                body: body.into(),
            })
            .await?)
    }

    /// Creates an object over the admin API and answers its id (the last part of `Location`).
    async fn create(&self, path: &str, body: &Value) -> Result<String, Box<dyn Error>> {
        let answer = self
            .send(
                Method::POST,
                &format!("{NAMED}{path}"),
                &[
                    ("content-type", "application/json"),
                    ("authorization", &format!("Bearer {}", self.token)),
                ],
                body.to_string(),
            )
            .await?;
        if answer.status != StatusCode::CREATED {
            let text = String::from_utf8_lossy(&answer.body).into_owned();
            return Err(format!("POST {path} answered {}: {text}", answer.status).into());
        }
        Ok(answer
            .headers
            .get(header::LOCATION)
            .and_then(|l| l.to_str().ok())
            .and_then(|l| l.rsplit('/').next())
            .unwrap_or_default()
            .to_owned())
    }

    /// A user with a password; their id is the subject of their ID tokens.
    async fn user(
        &self,
        username: &str,
        email: &str,
        verified: bool,
    ) -> Result<String, Box<dyn Error>> {
        self.create(
            &format!("/admin/realms/{}/users", self.name),
            &json!({
                "username": username,
                "enabled": true,
                "firstName": username,
                "lastName": "Test",
                "email": email,
                "emailVerified": verified,
                "credentials": [{"type": "password", "value": USER_PASSWORD, "temporary": false}],
            }),
        )
        .await
    }

    /// Follows `url` in a new browser, signs `username` in on Keycloak's page, and answers the query of the
    /// callback Keycloak sends the browser to.
    async fn sign_in(&self, url: &str, username: &str) -> Result<String, Box<dyn Error>> {
        let page = self.send(Method::GET, url, &[], String::new()).await?;
        let html = String::from_utf8_lossy(&page.body).into_owned();
        if page.status != StatusCode::OK {
            return Err(format!("the login page answered {}: {html}", page.status).into());
        }
        let action = html
            .split_once("id=\"kc-form-login\"")
            .and_then(|(_, rest)| rest.split_once("action=\""))
            .and_then(|(_, rest)| rest.split_once('"'))
            .map(|(action, _)| action.replace("&amp;", "&"))
            .ok_or("the login page has no form")?;
        let cookies: BTreeMap<&str, &str> = page
            .headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|c| c.to_str().ok()?.split(';').next()?.split_once('='))
            .collect();
        let cookies: Vec<String> = cookies.iter().map(|(n, v)| format!("{n}={v}")).collect();
        let answer = self
            .send(
                Method::POST,
                &action,
                &[
                    ("content-type", "application/x-www-form-urlencoded"),
                    ("cookie", &cookies.join("; ")),
                ],
                form(&[("username", username), ("password", USER_PASSWORD)]),
            )
            .await?;
        let location = answer
            .headers
            .get(header::LOCATION)
            .and_then(|l| l.to_str().ok())
            .ok_or_else(|| format!("the login form answered {} and no address", answer.status))?;
        let (callback, query) = location.split_once('?').ok_or("no query")?;
        if !callback.starts_with("https://krishiv.example.com/api/v1/auth/oidc/") {
            return Err(format!("Keycloak sent the browser to {callback}").into());
        }
        Ok(query.to_owned())
    }
}

/// A world signing in through the platform's own client, and an organization whose provider is `realm`.
async fn world_of(realm: &Realm) -> Result<(World, Uuid, String), Box<dyn Error>> {
    // The real time, as Keycloak's tokens carry it.
    let client = OutboundOidcClient::new(
        Arc::new(realm.carrier.clone()),
        Arc::new(OneSecret),
        Arc::new(SystemClock),
    );
    let world = World::built(SignInLimits::default(), None, Some(Arc::new(client))).await?;
    let org = world.organization().await?;
    let provider = world
        .provider(org, "Keycloak", &realm.issuer(), true)
        .await?
        .to_string();
    Ok((world, org, provider))
}

/// The reasons of the organization's refused sign-ins, in order.
async fn refused(world: &World, org: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
    Ok(world
        .sign_ins(org)
        .await?
        .into_iter()
        .filter_map(|(_, reason, _, _)| reason)
        .collect())
}

fn assert_refused(answer: &Answer, location: &str) {
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
    assert_eq!(answer.location.as_deref(), Some(location));
    assert!(cleared_and_session(answer).1.is_none(), "a session was set");
}

#[tokio::test]
async fn keycloak_binds_a_pending_person_by_a_verified_email_only() -> TestResult {
    let realm = Realm::new().await?;
    let (world, org, provider) = world_of(&realm).await?;
    let dee = world.pending(org, "Dee Roy", "dee@example.com").await?;
    realm.user("unverified", "dee@example.com", false).await?;
    let subject = realm.user("dee", "dee@example.com", true).await?;
    realm.user("second", "dee@example.com", true).await?;
    let pending = ("pending".to_owned(), true, vec![]);
    let bound = ("active".to_owned(), false, vec![subject]);

    // (who signs in at Keycloak, where the platform sends them, the person's row afterwards)
    for (username, location, person) in [
        ("unverified", NOT_ADDED, &pending),
        ("dee", "/w/x", &bound),
        // Another subject with the same verified address: refused, and nothing changes.
        ("second", NOT_ADDED, &bound),
        ("dee", "/w/x", &bound),
    ] {
        let begun = world.begun(&provider, json!({"next": "/w/x"})).await?;
        let query = realm.sign_in(&begun.url, username).await?;
        let done = world
            .callback(&provider, &query, Some(&begun.cookie))
            .await?;
        assert_eq!(done.location.as_deref(), Some(location), "{username}");
        let (cleared, session) = cleared_and_session(&done);
        assert!(cleared, "{username}");
        assert_eq!(session.is_some(), location == "/w/x", "{username}");
        assert_eq!(&world.person(org, dee).await?, person, "{username}");
    }
    assert_eq!(refused(&world, org).await?, ["not_added", "not_added"]);
    Ok(())
}

#[tokio::test]
async fn keycloak_callback_is_tied_to_the_browser_that_began() -> TestResult {
    let realm = Realm::new().await?;
    let (world, org, provider) = world_of(&realm).await?;
    let dee = world.pending(org, "Dee Roy", "dee@example.com").await?;
    realm.user("dee", "dee@example.com", true).await?;

    let begun = world.begun(&provider, json!({})).await?;
    let other = world.begun(&provider, json!({})).await?;
    let query = realm.sign_in(&begun.url, "dee").await?;
    // A real code and a valid `state`, but no cookie, then another browser's.
    for cookie in [None, Some(other.cookie.as_str())] {
        let done = world.callback(&provider, &query, cookie).await?;
        assert_refused(&done, START_AGAIN);
    }
    // The same code with a `state` the platform did not sign.
    let code = param(&format!("?{query}"), "code")
        .ok_or("no code")?
        .to_owned();
    let forged = format!("code={code}&state=forged");
    let done = world
        .callback(&provider, &forged, Some(&begun.cookie))
        .await?;
    assert_refused(&done, START_AGAIN);
    assert_eq!(world.person(org, dee).await?.0, "pending");
    assert_eq!(
        refused(&world, org).await?,
        ["cookie_mismatch", "cookie_mismatch", "state_invalid"]
    );

    // None of them used the code up: the browser that began signs in.
    let done = world
        .callback(&provider, &query, Some(&begun.cookie))
        .await?;
    assert_eq!(done.location.as_deref(), Some("/"));
    assert_eq!(world.person(org, dee).await?.0, "active");

    // A code is good once: Keycloak refuses it the second time.
    let done = world
        .callback(&provider, &query, Some(&begun.cookie))
        .await?;
    assert_refused(&done, START_AGAIN);
    assert_eq!(
        refused(&world, org).await?.last().map(String::as_str),
        Some("token_refused")
    );
    Ok(())
}

#[tokio::test]
async fn keycloak_token_with_another_nonce_is_refused() -> TestResult {
    let realm = Realm::new().await?;
    let (world, org, provider) = world_of(&realm).await?;
    let dee = world.pending(org, "Dee Roy", "dee@example.com").await?;
    realm.user("dee", "dee@example.com", true).await?;

    let begun = world.begun(&provider, json!({})).await?;
    let changed = begun.url.replace(
        &format!("nonce={}", begun.nonce),
        "nonce=another-sign-ins-nonce",
    );
    assert_ne!(changed, begun.url);
    let query = realm.sign_in(&changed, "dee").await?;
    let done = world
        .callback(&provider, &query, Some(&begun.cookie))
        .await?;
    assert_refused(&done, START_AGAIN);
    assert_eq!(world.person(org, dee).await?.0, "pending");
    assert_eq!(refused(&world, org).await?, ["nonce_mismatch"]);
    Ok(())
}
