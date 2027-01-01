// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
#![expect(clippy::expect_used, reason = "tests")]

use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::Mutex;

use axum::body::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use super::*;

/// A public address, to which no test connects: [`Local`] goes to the fake server instead.
const PUBLIC: &str = "93.184.216.34";
const TOKEN: &str = "a-token-of-the-customer";
const SECRET: &str = "a secret/of+the&customer";

/// What the fake server was asked.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    host: String,
    /// The path and the query.
    path: String,
    auth: Option<String>,
    body: String,
    headers: Vec<String>,
}

/// What it answers. `None`: nothing, ever.
type Answer = Option<(u16, String)>;

fn ok(body: &Value) -> Answer {
    Some((200, body.to_string()))
}

/// An error as the protocol writes one.
fn told(status: u16) -> Answer {
    let error = json!({"error": {"message": "no", "type": "SomeException", "code": status}});
    Some((status, error.to_string()))
}

#[derive(Debug)]
struct Names(HashMap<&'static str, &'static str>);

impl Resolve for Names {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        let found = self.0.get(host).copied();
        Box::pin(async move {
            let address = found.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            let address: IpAddr = address.parse().map_err(io::Error::other)?;
            Ok(vec![SocketAddr::new(address, port)])
        })
    }
}

/// Goes to the fake server, whatever the address is.
#[derive(Debug)]
struct Local(SocketAddr);

impl Dial for Local {
    fn dial(&self, _: SocketAddr) -> DialFuture<'_> {
        Box::pin(TcpStream::connect(self.0))
    }
}

struct Fake {
    net: Net,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Fake {
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("the requests").clone()
    }

    fn paths(&self) -> Vec<String> {
        self.seen().into_iter().map(|seen| seen.path).collect()
    }
}

/// A server for every name but `unknown.test`, over plain HTTP.
async fn fake(answer: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let at = listener.local_addr().expect("its address");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (answer, asked) = (Arc::new(answer), Arc::clone(&seen));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (answer, asked) = (Arc::clone(&answer), Arc::clone(&asked));
            let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                let (answer, asked) = (Arc::clone(&answer), Arc::clone(&asked));
                async move {
                    let (head, body) = request.into_parts();
                    let body = body.collect().await.expect("a body").to_bytes();
                    let text = |name: &str| {
                        let value = head.headers.get(name)?;
                        value.to_str().ok().map(str::to_owned)
                    };
                    let seen = Seen {
                        method: head.method.to_string(),
                        host: text("host").unwrap_or_default(),
                        path: head.uri.to_string(),
                        auth: text("authorization"),
                        body: String::from_utf8(body.to_vec()).expect("text"),
                        headers: head.headers.keys().map(ToString::to_string).collect(),
                    };
                    asked.lock().expect("the requests").push(seen.clone());
                    let Some((status, body)) = answer(&seen) else {
                        return std::future::pending().await;
                    };
                    let answer = hyper::Response::builder()
                        .status(status)
                        .header("location", "http://elsewhere.test/")
                        .body(Full::new(Bytes::from(body)))
                        .expect("an answer");
                    Ok::<_, Infallible>(answer)
                }
            });
            tokio::spawn(
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service),
            );
        }
    });
    let names = [
        ("catalog.test", PUBLIC),
        ("tokens.test", PUBLIC),
        ("elsewhere.test", PUBLIC),
        ("private.test", "10.1.2.3"),
        ("metadata.test", "169.254.169.254"),
    ];
    Fake {
        net: Net {
            resolver: Arc::new(Names(names.into())),
            dial: Arc::new(Local(at)),
            allow_http: true,
        },
        seen,
    }
}

fn target() -> CatalogTarget {
    CatalogTarget {
        uri: "http://catalog.test/api".to_owned(),
        warehouse: None,
        auth: "bearer".to_owned(),
        client_id: None,
        scope: None,
        token_uri: None,
        credential: Zeroizing::new(TOKEN.to_owned()),
        tls_ca: None,
        refuse: Vec::new(),
        schemas: None,
        table: None,
        expires_in_seconds: 30.0,
    }
}

fn with_secret() -> CatalogTarget {
    CatalogTarget {
        auth: "oauth2_client_credentials".to_owned(),
        client_id: Some("krishiv".to_owned()),
        credential: Zeroizing::new(SECRET.to_owned()),
        ..target()
    }
}

/// This machine's own addresses are not read: no test is about them.
fn rules() -> Rules {
    Rules::new(Vec::new(), true)
}

fn plain_config() -> Answer {
    ok(&json!({"defaults": {}, "overrides": {}}))
}

/// The checks as `reach:passed`, and a failed one with its reason.
fn words(found: &Found) -> Vec<String> {
    let all = found.report().into_iter();
    all.map(|check| {
        let word = check.reason.unwrap_or(check.result);
        format!("{}:{word}", check.name)
    })
    .collect()
}

async fn tested(target: &CatalogTarget, rules: &Rules, net: &Net) -> Vec<String> {
    let mut found = Found::of(NAMES);
    test(target, rules, net, &mut found).await;
    words(&found)
}

async fn listed(target: &CatalogTarget, net: &Net, time: Duration) -> Result<super::Names, String> {
    let mut found = Found::of(NAMES);
    let until = Instant::now() + time;
    let names = list(target, &rules(), net, until, &mut found).await;
    names.ok_or_else(|| found.failure().expect("a reason").0.to_owned())
}

/// Longer than any test needs.
const PATIENCE: Duration = Duration::from_secs(60);

/// A listing as text: `a.b: t, v (view)`, with `…` where something was left out.
fn shown(names: &super::Names) -> Vec<String> {
    let all = names.namespaces.iter().map(|namespace| {
        let tables: Vec<String> = namespace
            .tables
            .iter()
            .map(|t| format!("{}{}", t.name, if t.view { " (view)" } else { "" }))
            .collect();
        let cut = if namespace.truncated { " …" } else { "" };
        format!("{}: {}{cut}", namespace.name, tables.join(", "))
    });
    let mut all: Vec<String> = all.collect();
    if names.truncated {
        all.push("…".to_owned());
    }
    all
}

const PASSED: [&str; 4] = [
    "reach:passed",
    "tls:passed",
    "login:passed",
    "catalog:passed",
];

#[tokio::test]
async fn a_catalog_is_tested_by_its_configuration_and_its_namespaces() {
    let fake = fake(|seen| match seen.path.as_str() {
        "/api/v1/config?warehouse=my%20lake%2F1" => ok(&json!({
            "defaults": {"prefix": "other"},
            // Another address is not gone to.
            "overrides": {"prefix": "ws/lake%201", "uri": "http://elsewhere.test"},
        })),
        "/api/v1/ws/lake%201/namespaces" => ok(&json!({"namespaces": []})),
        _ => told(404),
    })
    .await;
    let target = CatalogTarget {
        warehouse: Some("my lake/1".to_owned()),
        ..target()
    };
    assert_eq!(tested(&target, &rules(), &fake.net).await, PASSED);
    let seen = fake.seen();
    assert_eq!(seen.len(), 2);
    for seen in seen {
        assert_eq!(seen.host, "catalog.test");
        assert_eq!(seen.method, "GET");
        assert_eq!(seen.auth.as_deref(), Some("Bearer a-token-of-the-customer"));
        // Nothing asks for credentials of the storage.
        assert!(
            !seen
                .headers
                .contains(&"x-iceberg-access-delegation".to_owned())
        );
    }
}

#[tokio::test]
async fn each_refusal_has_its_check_and_word() {
    let html = |status| Some((status, "<html>".to_owned()));
    let empty = || ok(&json!({}));
    let cases = [
        // The configuration.
        (told(401), None, "login:token_refused"),
        (told(403), None, "catalog:catalog_forbidden"),
        (told(404), None, "catalog:warehouse_missing"),
        (told(400), None, "catalog:warehouse_missing"),
        (html(404), None, "catalog:not_a_catalog"),
        (html(302), None, "catalog:not_a_catalog"),
        (html(200), None, "catalog:not_a_catalog"),
        (empty(), None, "catalog:not_a_catalog"),
        (html(503), None, "catalog:catalog_error"),
        (html(429), None, "catalog:catalog_error"),
        // The namespaces.
        (plain_config(), Some(told(403)), "catalog:catalog_forbidden"),
        (plain_config(), Some(told(500)), "catalog:catalog_error"),
        (plain_config(), Some(empty()), "catalog:not_a_catalog"),
    ];
    for (config, namespaces, expected) in cases {
        let case = format!("{config:?} {namespaces:?}");
        let fake = fake(move |seen| {
            if seen.path.ends_with("/config") {
                config.clone()
            } else {
                namespaces.clone().flatten()
            }
        })
        .await;
        let words = tested(&target(), &rules(), &fake.net).await;
        assert_eq!(&words[..2], ["reach:passed", "tls:passed"], "{case}");
        let (check, _) = expected.split_once(':').expect("a check");
        let at = NAMES.iter().position(|n| *n == check).expect("a check");
        assert_eq!(words[at], expected, "{case}");
        let before = words[..at].iter().all(|w| w.ends_with(":passed"));
        let after = words[at + 1..].iter().all(|w| w.ends_with(":not_run"));
        assert!(before && after, "{case}: {words:?}");
        // A redirect is not followed.
        assert!(fake.seen().iter().all(|s| s.host == "catalog.test"));
    }
}

#[tokio::test]
async fn a_prefix_that_leaves_the_protocols_folder_is_not_used() {
    for prefix in ["..", "a/../../b", "%2E%2e", "a//b", "a?b", "a#b", "a b"] {
        let body = json!({"defaults": {}, "overrides": {"prefix": prefix}});
        let fake = fake(move |_| ok(&body)).await;
        let words = tested(&target(), &rules(), &fake.net).await;
        assert_eq!(words[3], "catalog:not_a_catalog", "{prefix}");
        assert_eq!(fake.seen().len(), 1, "{prefix}");
    }
}

fn token_or_catalog(seen: &Seen) -> Answer {
    match seen.path.as_str() {
        "/api/v1/oauth/tokens" | "/token" => {
            ok(&json!({"access_token": "given", "token_type": "Bearer", "expires_in": 3600}))
        }
        _ if seen.auth.as_deref() != Some("Bearer given") => told(401),
        "/api/v1/config" => plain_config(),
        _ => ok(&json!({"namespaces": [["sales"]]})),
    }
}

#[tokio::test]
async fn a_secret_is_changed_for_a_token_at_the_catalog() {
    let fake = fake(token_or_catalog).await;
    assert_eq!(tested(&with_secret(), &rules(), &fake.net).await, PASSED);
    let seen = fake.seen();
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, "/api/v1/oauth/tokens");
    assert_eq!(
        seen[0].body,
        "grant_type=client_credentials&client_id=krishiv&scope=catalog\
         &client_secret=a%20secret%2Fof%2Bthe%26customer"
    );
    // The secret goes nowhere else.
    for seen in &seen[1..] {
        assert!(seen.body.is_empty() && !seen.path.contains("secret"));
    }
}

#[tokio::test]
async fn another_token_server_gets_the_secret_and_the_catalog_does_not() {
    let fake = fake(token_or_catalog).await;
    let target = CatalogTarget {
        token_uri: Some("http://tokens.test/token".to_owned()),
        ..with_secret()
    };
    assert_eq!(tested(&target, &rules(), &fake.net).await, PASSED);
    let seen = fake.seen();
    let hosts: Vec<&str> = seen.iter().map(|s| s.host.as_str()).collect();
    let catalog = "catalog.test";
    assert_eq!(hosts, [catalog, "tokens.test", catalog, catalog]);
    // No scope is made up for a server whose scopes are not known.
    assert!(!seen[1].body.contains("scope"));
    assert_eq!(seen[0].auth, None);
}

#[tokio::test]
async fn a_token_that_is_not_given_is_told_at_the_sign_in() {
    let cases = [
        (told(401), "token_refused"),
        (told(400), "token_refused"),
        (Some((302, String::new())), "token_refused"),
        (Some((200, "<html>".to_owned())), "token_refused"),
        (ok(&json!({"access_token": ""})), "token_refused"),
        (ok(&json!({"access_token": "a\nb"})), "token_refused"),
        (
            ok(&json!({"access_token": "a", "token_type": "mac"})),
            "token_refused",
        ),
        (told(503), "catalog_error"),
    ];
    for own in [true, false] {
        for (answer, word) in cases.clone() {
            let case = format!("{own} {answer:?}");
            let fake = fake(move |seen| match seen.method.as_str() {
                "POST" => answer.clone(),
                _ => told(401),
            })
            .await;
            let target = CatalogTarget {
                token_uri: (!own).then(|| "http://tokens.test/token".to_owned()),
                ..with_secret()
            };
            let login = format!("login:{word}");
            let expected = ["reach:passed", "tls:passed", &login, "catalog:not_run"];
            assert_eq!(
                tested(&target, &rules(), &fake.net).await,
                expected,
                "{case}"
            );
        }
    }
    // A token server that is not found is no fault of the catalog's address.
    let fake = fake(|_| told(401)).await;
    let target = CatalogTarget {
        token_uri: Some("http://unknown.test/token".to_owned()),
        ..with_secret()
    };
    let words = tested(&target, &rules(), &fake.net).await;
    assert_eq!(
        words[..3],
        ["reach:passed", "tls:passed", "login:dns_failed"]
    );
}

#[tokio::test]
async fn an_address_that_is_refused_gets_no_connection() {
    let fake = fake(|_| plain_config()).await;
    let refusing = |address: &str| CatalogTarget {
        refuse: vec![address.to_owned()],
        ..target()
    };
    let at = |uri: &str| CatalogTarget {
        uri: uri.to_owned(),
        ..target()
    };
    let token_at = |uri: &str| CatalogTarget {
        token_uri: Some(uri.to_owned()),
        ..with_secret()
    };
    for (target, check, word) in [
        (at("http://unknown.test"), 0, "reach:dns_failed"),
        (at("http://metadata.test"), 0, "reach:egress_refused"),
        (at("http://169.254.169.254"), 0, "reach:egress_refused"),
        (at("http://127.0.0.1:9"), 0, "reach:egress_refused"),
        (at("http://[::1]:9"), 0, "reach:egress_refused"),
        (refusing(PUBLIC), 0, "reach:egress_refused"),
        // `platformd` sent what is no address, so nothing can be judged.
        (refusing("the store"), 0, "reach:egress_refused"),
        (
            token_at("http://metadata.test/t"),
            2,
            "login:egress_refused",
        ),
    ] {
        let before = fake.seen().len();
        let words = tested(&target, &rules(), &fake.net).await;
        assert_eq!(words[check], word, "{}", target.uri);
        // Only the first question to the catalog, when it is the token server that is refused.
        assert_eq!(fake.seen().len() - before, usize::from(check == 2));
    }
    let denied = Rules::new(vec!["93.184.216.0/24".parse().expect("a range")], true);
    let words = tested(&target(), &denied, &fake.net).await;
    assert_eq!(words[0], "reach:egress_refused");
}

#[tokio::test]
async fn a_catalog_at_a_private_address_is_reached() {
    let fake = fake(|seen| {
        if seen.path.ends_with("/config") {
            plain_config()
        } else {
            ok(&json!({"namespaces": []}))
        }
    })
    .await;
    for uri in ["http://private.test", "http://10.1.2.3:8181"] {
        let target = CatalogTarget {
            uri: uri.to_owned(),
            ..target()
        };
        assert_eq!(tested(&target, &rules(), &fake.net).await, PASSED, "{uri}");
    }
}

#[tokio::test]
async fn a_server_without_tls_gets_nothing() {
    let fake = fake(|_| plain_config()).await;
    let net = Net {
        allow_http: false,
        ..fake.net.clone()
    };
    let secure = CatalogTarget {
        uri: "https://catalog.test".to_owned(),
        ..target()
    };
    let words = tested(&secure, &rules(), &net).await;
    assert_eq!(words[..2], ["reach:passed", "tls:tls_failed"]);
    // `platformd` takes no `http`. If it did, nothing would be sent.
    let words = tested(&target(), &rules(), &net).await;
    assert_eq!(words[0], "reach:dns_failed");
    let broken = CatalogTarget {
        tls_ca: Some("no certificate".to_owned()),
        ..secure
    };
    let words = tested(&broken, &rules(), &net).await;
    assert_eq!(words[..2], ["reach:not_run", "tls:ca_unusable"]);
    assert!(fake.seen().is_empty());
}

#[tokio::test]
async fn a_port_without_a_server_refuses() {
    let free = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let at = free.local_addr().expect("its address");
    drop(free);
    let net = Net {
        dial: Arc::new(Local(at)),
        ..fake(|_| None).await.net
    };
    let words = tested(&target(), &rules(), &net).await;
    assert_eq!(words[0], "reach:tcp_refused");
}

/// `sales` with `sales.eu` below it, and a namespace whose level has a dot.
fn tree(seen: &Seen) -> Answer {
    let all = |names: &[&str]| -> Value { names.iter().map(|n| json!({"name": n})).collect() };
    match seen.path.as_str() {
        "/api/v1/config" => plain_config(),
        "/api/v1/namespaces" => ok(&json!({
            "namespaces": [["sales"], ["a.b"]], "next-page-token": "p/2",
        })),
        "/api/v1/namespaces?pageToken=p%2F2" => {
            ok(&json!({"namespaces": [["empty"], ["closed"]], "next-page-token": null}))
        }
        "/api/v1/namespaces?parent=sales" => ok(&json!({"namespaces": [["sales", "eu"]]})),
        // One that does not know `parent` sends the first ones again.
        "/api/v1/namespaces?parent=empty" => ok(&json!({"namespaces": [["sales"], ["empty"]]})),
        "/api/v1/namespaces/sales/tables" => {
            ok(&json!({"identifiers": all(&["orders", "a b"]), "next-page-token": "2"}))
        }
        "/api/v1/namespaces/sales/tables?pageToken=2" => {
            ok(&json!({"identifiers": all(&["items"])}))
        }
        "/api/v1/namespaces/sales/views" => ok(&json!({"identifiers": all(&["totals"])})),
        "/api/v1/namespaces/sales%1Feu/tables" => ok(&json!({"identifiers": all(&["eu"])})),
        "/api/v1/namespaces/empty/tables" => ok(&json!({"identifiers": []})),
        "/api/v1/namespaces/closed/tables" => told(403),
        _ => told(404),
    }
}

#[tokio::test]
async fn a_listing_has_the_names_of_all_namespaces_and_says_what_it_left_out() {
    let fake = fake(tree).await;
    let names = listed(&target(), &fake.net, PATIENCE).await.expect("names");
    let expected = [
        "closed:  …",
        "empty: ",
        "sales: orders, a b, items, totals (view)",
        "sales.eu: eu",
        // `a.b`, which could not be told from `b` in `a`.
        "…",
    ];
    assert_eq!(shown(&names), expected);
}

#[tokio::test]
async fn a_listing_of_named_namespaces_reads_those_alone() {
    let fake = fake(tree).await;
    let only = |names: &[&str]| CatalogTarget {
        schemas: Some(names.iter().map(|n| (*n).to_owned()).collect()),
        ..target()
    };
    let named = only(&["sales.eu", "gone", "closed"]);
    let names = listed(&named, &fake.net, PATIENCE).await.expect("names");
    assert_eq!(shown(&names), ["closed:  …", "sales.eu: eu"]);
    assert!(fake.paths().iter().all(|p| !p.contains("parent")));
    // That not one could be read is no listing.
    let refused = listed(&only(&["closed"]), &fake.net, PATIENCE).await;
    assert_eq!(refused.err().as_deref(), Some("catalog_forbidden"));
}

#[tokio::test]
async fn a_catalog_that_says_it_has_no_views_is_not_asked_for_them() {
    let fake = fake(|seen| match seen.path.as_str() {
        "/api/v1/config" => ok(&json!({
            "defaults": {}, "overrides": {}, "endpoints": ["GET /v1/{prefix}/namespaces/{namespace}/tables"],
        })),
        _ => tree(seen),
    })
    .await;
    let names = listed(&target(), &fake.net, PATIENCE).await.expect("names");
    assert!(shown(&names).contains(&"sales: orders, a b, items".to_owned()));
    assert!(fake.paths().iter().all(|p| !p.contains("/views")));
}

#[tokio::test]
async fn a_listing_keeps_what_it_read_when_its_time_is_over() {
    let fake = fake(|seen| match seen.path.as_str() {
        "/api/v1/namespaces/sales%1Feu/tables" => None,
        _ => tree(seen),
    })
    .await;
    let time = TO_HAND_OVER + Duration::from_secs(3);
    let names = listed(&target(), &fake.net, time).await.expect("names");
    let shown = shown(&names);
    assert!(shown.contains(&"sales: orders, a b, items, totals (view)".to_owned()));
    assert!(shown.contains(&"sales.eu:  …".to_owned()), "{shown:?}");
    assert_eq!(shown.last().map(String::as_str), Some("…"));
}

#[tokio::test]
async fn pages_that_do_not_end_are_left() {
    let fake = fake(|seen| match seen.path.as_str() {
        "/api/v1/config" => plain_config(),
        "/api/v1/namespaces" => ok(&json!({"namespaces": [["s"]]})),
        path if path.contains("/tables") => {
            ok(&json!({"identifiers": [{"name": "t"}], "next-page-token": "again"}))
        }
        _ => told(404),
    })
    .await;
    let names = listed(&target(), &fake.net, PATIENCE).await.expect("names");
    assert_eq!(shown(&names), ["s: t, t …"]);
}

#[tokio::test]
async fn an_answer_that_is_too_large_is_asked_for_in_pages() {
    let fake = fake(|seen| match seen.path.as_str() {
        "/api/v1/config" => plain_config(),
        "/api/v1/namespaces" => Some((200, " ".repeat(NAMES_BODY + 1))),
        "/api/v1/namespaces?pageToken=&pageSize=1000" => {
            ok(&json!({"namespaces": [["a"]], "next-page-token": "2"}))
        }
        "/api/v1/namespaces?pageToken=2&pageSize=1000" => ok(&json!({"namespaces": [["b"]]})),
        path if path.ends_with("/tables") => ok(&json!({"identifiers": []})),
        _ => told(404),
    })
    .await;
    let names = listed(&target(), &fake.net, PATIENCE).await.expect("names");
    assert_eq!(shown(&names), ["a: ", "b: "]);
}

fn field(id: i64, name: &str, required: bool, of: &Value) -> Value {
    json!({"id": id, "name": name, "required": required, "type": of})
}

async fn read(
    answer: Answer,
    schema: &str,
    name: &str,
    view: bool,
) -> (Result<Schema, String>, Fake) {
    let fake = fake(move |seen| {
        if seen.path.ends_with("/config") {
            plain_config()
        } else {
            answer.clone()
        }
    })
    .await;
    let at = TableName {
        schema: schema.to_owned(),
        name: name.to_owned(),
        view,
    };
    let mut found = Found::of(NAMES);
    let schema = table(&target(), &at, &rules(), &fake.net, &mut found).await;
    let schema = schema.ok_or_else(|| found.failure().expect("a reason").0.to_owned());
    (schema, fake)
}

#[tokio::test]
async fn a_table_is_read_with_the_schema_that_holds_now() {
    let mut note = field(2, "note", false, &json!("string"));
    note["doc"] = json!("what was said");
    let answer = ok(&json!({
        "metadata-location": "s3://elsewhere/metadata.json",
        "config": {"s3.secret-access-key": "a key that nobody asked for"},
        "metadata": {
            "format-version": 2,
            "current-schema-id": 1,
            "schemas": [
                {"type": "struct", "schema-id": 0, "fields": [field(1, "old", true, &json!("int"))]},
                {
                    "type": "struct", "schema-id": 1, "identifier-field-ids": [1],
                    "fields": [field(1, "id", true, &json!("long")), note],
                },
            ],
            "properties": {"comment": "all orders", "owner": "x"},
        },
    }));
    let (schema, fake) = read(answer, "sales.eu", "a b/c", false).await;
    let schema = schema.expect("a table");
    assert_eq!(schema.name, "sales.eu");
    assert!(!schema.truncated);
    let [table] = schema.tables.try_into().ok().expect("one table");
    assert_eq!(table.name, "a b/c");
    assert!(table.kind == TableKind::Table);
    assert_eq!(table.comment.as_deref(), Some("all orders"));
    assert_eq!(table.primary_key, ["id"]);
    assert_eq!(table.estimated_rows, None);
    let columns: Vec<_> = table
        .columns
        .iter()
        .map(|c| {
            (
                c.name.as_str(),
                c.data_type.as_str(),
                c.nullable,
                c.comment.as_deref(),
            )
        })
        .collect();
    let expected = [
        ("id", "bigint", false, None),
        ("note", "string", true, Some("what was said")),
    ];
    assert_eq!(columns, expected);
    let path = "/api/v1/namespaces/sales%1Feu/tables/a%20b%2Fc?snapshots=refs";
    assert_eq!(fake.paths()[1], path);
}

#[tokio::test]
async fn a_view_is_read_with_the_schema_of_its_current_version() {
    let answer = ok(&json!({"metadata": {
        "current-version-id": 2,
        "versions": [{"version-id": 1, "schema-id": 0}, {"version-id": 2, "schema-id": 7}],
        "schemas": [
            {"schema-id": 0, "fields": []},
            {"schema-id": 7, "fields": [field(1, "n", false, &json!("int"))]},
        ],
    }}));
    let (schema, fake) = read(answer, "s", "v", true).await;
    let table = &schema.expect("a view").tables[0];
    assert!(table.kind == TableKind::View);
    assert_eq!(table.columns[0].name, "n");
    assert_eq!(fake.paths()[1], "/api/v1/namespaces/s/views/v");
}

#[tokio::test]
async fn a_table_of_the_first_format_version_has_one_schema() {
    let fields = [field(1, "n", false, &json!("int"))];
    let answer = ok(&json!({"metadata": {"schema": {"fields": fields}}}));
    let (schema, _) = read(answer, "s", "t", false).await;
    assert_eq!(
        schema.expect("a table").tables[0].columns[0].data_type,
        "int"
    );
}

#[tokio::test]
async fn a_table_that_is_not_read_has_its_reason() {
    for (answer, reason) in [
        (told(404), "table_missing"),
        (told(403), "catalog_forbidden"),
        (told(401), "token_refused"),
        (told(500), "catalog_error"),
        (ok(&json!({"metadata": {}})), "not_a_catalog"),
        (Some((200, " ".repeat(TABLE_BODY + 1))), "server_error"),
    ] {
        let (read, _) = read(answer, "s", "t", false).await;
        assert_eq!(read.err().as_deref(), Some(reason));
    }
    // A name that would be another folder in the path is not asked for.
    for name in [".", ".."] {
        let (read, fake) = read(told(500), "s", name, false).await;
        assert_eq!(read.err().as_deref(), Some("table_missing"));
        assert!(fake.paths().iter().all(|p| p.ends_with("/config")));
    }
}

#[test]
fn a_key_inside_a_struct_is_not_shown() {
    let metadata = json!({
        "current-schema-id": 0,
        "schemas": [{
            "schema-id": 0, "identifier-field-ids": [1, 9], "fields": [field(1, "id", true, &json!("long"))],
        }],
    });
    let metadata = serde_json::from_value(metadata).expect("metadata");
    let at = TableName {
        schema: "s".to_owned(),
        name: "t".to_owned(),
        view: false,
    };
    let table = table_of(metadata, &at).expect("a table");
    assert!(table.primary_key.is_empty());
}

#[test]
fn every_type_has_the_name_that_spark_has() {
    let list =
        json!({"type": "list", "element-id": 3, "element-required": true, "element": "long"});
    let map = json!({
        "type": "map", "key-id": 4, "key": "string", "value-id": 5, "value": list, "value-required": false,
    });
    let fields = [
        field(6, "a", true, &json!("uuid")),
        field(7, "b", false, &map),
    ];
    for (of, name) in [
        (json!("boolean"), "boolean"),
        (json!("int"), "int"),
        (json!("long"), "bigint"),
        (json!("float"), "float"),
        (json!("double"), "double"),
        (json!("decimal(10, 2)"), "decimal(10,2)"),
        (json!("date"), "date"),
        (json!("time"), "time"),
        (json!("timestamp"), "timestamp_ntz"),
        (json!("timestamptz"), "timestamp"),
        (json!("string"), "string"),
        (json!("uuid"), "string"),
        (json!("fixed[16]"), "binary"),
        (json!("binary"), "binary"),
        (json!("variant"), "variant"),
        (list.clone(), "array<bigint>"),
        (map.clone(), "map<string,array<bigint>>"),
        (
            json!({"type": "struct", "fields": fields}),
            "struct<a:string,b:map<string,array<bigint>>>",
        ),
        // Of a later version of the format.
        (json!("geometry(srid:1)"), "geometry(srid:1)"),
        (json!({"type": "list"}), r#"{"type":"list"}"#),
    ] {
        assert_eq!(type_name(&of), name);
    }
}

/// The address of an Iceberg REST server over plain HTTP, such as `http://127.0.0.1:8181`, as the conformance suite
/// takes it (`tests/catalog-conformance`, with `CATALOG_WAREHOUSE` and `CATALOG_TOKEN`).
const SERVER_VAR: &str = "CATALOG_URI";

/// The status and the body of the answer to one request, sent by hand: the code under test only reads.
async fn asked(
    at: SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    body: Option<&Value>,
) -> io::Result<(u16, Value)> {
    let body = body.map(Value::to_string).unwrap_or_default();
    // Version 1.0: the server closes the connection, and sends the body in one piece.
    let head = format!(
        "{method} {path} HTTP/1.0\r\nhost: catalog.test\r\nauthorization: Bearer {token}\r\n\
         content-type: application/json\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    let mut tcp = TcpStream::connect(at).await?;
    tcp.write_all(head.as_bytes()).await?;
    tcp.write_all(body.as_bytes()).await?;
    let mut read = String::new();
    tcp.read_to_string(&mut read).await?;
    let (head, body) = read.split_once("\r\n\r\n").unwrap_or_default();
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok());
    let status = status.ok_or_else(|| io::Error::other("no status"))?;
    Ok((status, serde_json::from_str(body).unwrap_or_default()))
}

/// What the tests above take from the protocol's text, a real server does: a namespace with a table and a view is
/// made on it, listed and read.
#[tokio::test]
#[ignore = "needs an Iceberg REST server (CATALOG_URI)"]
async fn a_real_server_is_tested_listed_and_read() {
    let uri = std::env::var(SERVER_VAR).expect("CATALOG_URI");
    let uri = Url::parse(&uri).expect("an address");
    let at = uri.socket_addrs(|| None).expect("a host and a port")[0];
    let base = uri.path().trim_end_matches('/');
    let set = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let warehouse = set("CATALOG_WAREHOUSE");
    let token = set("CATALOG_TOKEN").unwrap_or_else(|| TOKEN.to_owned());

    // A server that was just started does not listen at once.
    let config = warehouse.as_ref().map_or_else(
        || format!("{base}/v1/config"),
        |warehouse| format!("{base}/v1/config?warehouse={}", escaped(warehouse)),
    );
    let since = Instant::now();
    let config = loop {
        let answer = asked(at, "GET", &config, &token, None).await;
        if let Ok((200, config)) = answer {
            break config;
        }
        assert!(since.elapsed() < Duration::from_secs(60), "{answer:?}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let prefix = config["overrides"]["prefix"].as_str();
    let prefix = prefix.or_else(|| config["defaults"]["prefix"].as_str());
    let root = prefix.map_or_else(
        || format!("{base}/v1"),
        |prefix| format!("{base}/v1/{prefix}"),
    );
    let make = async |path: &str, body: Value| {
        let path = format!("{root}/namespaces{path}");
        let answer = asked(at, "POST", &path, &token, Some(&body)).await;
        answer.expect("an answer")
    };

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let sales = format!("sales_{}", now.expect("the time").as_millis());
    let made = make("", json!({"namespace": [sales], "properties": {}})).await;
    assert_eq!(made.0, 200, "{made:?}");
    // A server may have one level only, as our own has.
    let nested = make("", json!({"namespace": [sales, "eu"], "properties": {}})).await;
    let nested = nested.0 == 200;
    let mut note = field(2, "note", false, &json!("string"));
    note["doc"] = json!("what was said");
    let tags =
        json!({"type": "list", "element-id": 4, "element": "string", "element-required": false});
    let schema = json!({
        "type": "struct", "schema-id": 0, "identifier-field-ids": [1],
        "fields": [field(1, "id", true, &json!("long")), note, field(3, "tags", false, &tags)],
    });
    let orders = json!({"name": "orders", "schema": schema, "stage-create": false});
    let made = make(&format!("/{sales}/tables"), orders.clone()).await;
    assert_eq!(made.0, 200, "{made:?}");
    if nested {
        let made = make(&format!("/{sales}%1Feu/tables"), orders).await;
        assert_eq!(made.0, 200, "{made:?}");
    }
    let totals = json!({
        "name": "totals",
        "schema": {"type": "struct", "schema-id": 0, "fields": [field(1, "n", false, &json!("long"))]},
        "view-version": {
            "version-id": 1, "timestamp-ms": 1_700_000_000_000_i64, "schema-id": 0, "summary": {},
            "representations": [{"type": "sql", "sql": "SELECT 1 AS n", "dialect": "spark"}],
            "default-namespace": [sales],
        },
        "properties": {},
    });
    let made = make(&format!("/{sales}/views"), totals).await;
    assert_eq!(made.0, 200, "{made:?}");

    // The address of this machine is refused, so the name is a public one and the dialer goes to the server.
    let net = Net {
        resolver: Arc::new(Names([("catalog.test", PUBLIC)].into())),
        dial: Arc::new(Local(at)),
        allow_http: true,
    };
    let target = || CatalogTarget {
        uri: format!("http://catalog.test{base}"),
        warehouse: warehouse.clone(),
        credential: Zeroizing::new(token.clone()),
        ..target()
    };
    assert_eq!(tested(&target(), &rules(), &net).await, PASSED);

    let names = listed(&target(), &net, PATIENCE).await.expect("names");
    let mut expected = vec![format!("{sales}: orders, totals (view)")];
    if nested {
        expected.push(format!("{sales}.eu: orders"));
    }
    let of_this = |line: &String| line.starts_with(&sales);
    let all: Vec<_> = shown(&names).into_iter().filter(of_this).collect();
    assert_eq!(all, expected);
    assert!(!names.truncated);
    let only = CatalogTarget {
        schemas: Some(vec![sales.clone(), "gone".to_owned()]),
        ..target()
    };
    let names = listed(&only, &net, PATIENCE).await.expect("names");
    assert_eq!(shown(&names), expected[..1]);

    let read = async |name: &str, view: bool| {
        let (schema, name) = (sales.clone(), name.to_owned());
        let at = TableName { schema, name, view };
        let mut found = Found::of(NAMES);
        let read = table(&target(), &at, &rules(), &net, &mut found).await;
        read.ok_or_else(|| found.failure().expect("a reason").0)
    };
    let columns = |schema: &Schema| -> Vec<(String, String, bool, Option<String>)> {
        let all = schema.tables[0].columns.iter();
        all.map(|c| {
            (
                c.name.clone(),
                c.data_type.clone(),
                c.nullable,
                c.comment.clone(),
            )
        })
        .collect()
    };
    let column = |name: &str, of: &str, nullable: bool, comment: Option<&str>| {
        let comment = comment.map(str::to_owned);
        (name.to_owned(), of.to_owned(), nullable, comment)
    };
    let orders = read("orders", false).await.expect("a table");
    assert_eq!(orders.tables[0].primary_key, ["id"]);
    assert_eq!(
        columns(&orders),
        [
            column("id", "bigint", false, None),
            column("note", "string", true, Some("what was said")),
            column("tags", "array<string>", true, None),
        ]
    );
    let totals = read("totals", true).await.expect("a view");
    assert_eq!(columns(&totals), [column("n", "bigint", true, None)]);
    assert_eq!(read("none", false).await.err(), Some("table_missing"));
}
