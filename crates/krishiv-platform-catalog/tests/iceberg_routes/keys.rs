// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Storage keys of one table through the routes, with a fake store of keys: who gets a key, for what, and what every
//! refusal says, records and does not say. The real keys on a real object store are tested in `platformd`.

use axum::http::HeaderMap;
use krishiv_platform_api::internal::{
    InternalCaller, Profile, Program, ProgramCaller, TokenCaller, TokenKind,
};
use krishiv_platform_catalog::iceberg::keys::{
    ACCESS, Access, Asker, DELEGATION, KeyAsk, KeyError, KeyFuture, StorePlace, TableKey, TableKeys,
};
use krishiv_platform_ext::storage::VendedKey;
use krishiv_platform_types::clock::Clock as _;
use krishiv_platform_types::log::Cause;

use super::*;

const SECRET: &str = "canary-secret";
const SESSION: &str = "canary-session";

/// What the fake store of keys answers.
#[derive(Debug, Clone, Copy, Default)]
enum Reply {
    /// A key of fifteen minutes.
    #[default]
    Key,
    /// This install gives no keys for the table.
    None,
    Refused,
    Unavailable,
    TooMany,
}

/// Cuts keys that last fifteen minutes from `clock`, and keeps what it was asked.
#[derive(Debug)]
pub(crate) struct FakeKeys {
    clock: Arc<ManualClock>,
    reply: Mutex<Reply>,
    asked: Mutex<Vec<(Uuid, Uuid, Access)>>,
    /// For whom, offers included.
    askers: Mutex<Vec<Asker>>,
}

impl TableKeys for FakeKeys {
    fn offers(&self, _: Uuid, _: &TableRow, asker: Asker) -> bool {
        if let Ok(mut askers) = self.askers.lock() {
            askers.push(asker);
        }
        !matches!(self.reply.lock().as_deref(), Ok(Reply::None))
    }

    fn cut<'a>(&'a self, ask: KeyAsk<'a>) -> KeyFuture<'a> {
        Box::pin(async move {
            if let Ok(mut asked) = self.asked.lock() {
                asked.push((ask.org_id, ask.principal_id, ask.access));
            }
            if let Ok(mut askers) = self.askers.lock() {
                askers.push(ask.asker);
            }
            let reply = self.reply.lock().map_or(Reply::Refused, |r| *r);
            match reply {
                Reply::None => Ok(None),
                Reply::Refused => Err(KeyError::Refused),
                Reply::Unavailable => Err(KeyError::Unavailable(Cause::new("no answer"))),
                Reply::TooMany => Err(KeyError::TooMany {
                    retry_after: Duration::from_millis(6_500),
                }),
                Reply::Key => {
                    let key = VendedKey {
                        access_key_id: "canary-id".to_owned(),
                        secret_access_key: SECRET.to_owned(),
                        session_token: Some(SESSION.to_owned()),
                        expires_at: Some(self.clock.now() + SignedDuration::from_mins(15)),
                    };
                    let place = StorePlace {
                        endpoint: "https://store.example.com".to_owned(),
                        region: "eu-central-1".to_owned(),
                    };
                    TableKey::new(&ask.table.location, place, key).map(Some)
                }
            }
        })
    }
}

/// An answer with its headers and what was logged.
struct Got {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
    logged: Vec<String>,
}

impl Got {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    fn class(&self) -> &str {
        self.body["error"]["krishiv_error_class"]
            .as_str()
            .unwrap_or_default()
    }
}

/// A table whose install gives keys.
struct Keyed {
    t: Table,
    keys: Arc<FakeKeys>,
    clock: Arc<ManualClock>,
    /// Who sends the request, when it is a caller of ours.
    internal: Option<InternalCaller>,
}

const LOAD: &str = "";
const CREDENTIALS: &str = "/credentials";
const DELEGATED: (&str, &str) = (DELEGATION, "vended-credentials");
const WRITE: (&str, &str) = (ACCESS, "write");

impl Keyed {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let mut t = Table::new().await?;
        // The start of a key's ten minutes, so that a test knows when they end.
        let clock = Arc::new(ManualClock::at(Timestamp::from_second(1_800_000_000)?));
        let keys = Arc::new(FakeKeys {
            clock: clock.clone(),
            reply: Mutex::default(),
            asked: Mutex::default(),
            askers: Mutex::default(),
        });
        t.memory.keys = Some(keys.clone());
        Ok(Self {
            t,
            keys,
            clock,
            internal: None,
        })
    }

    fn reply(&self, reply: Reply) -> TestResult {
        *self.keys.reply.lock().map_err(|e| e.to_string())? = reply;
        Ok(())
    }

    /// What the store of keys was asked since the last call.
    fn asked(&self) -> Result<Vec<Access>, Box<dyn Error>> {
        let mut asked = self.keys.asked.lock().map_err(|e| e.to_string())?;
        for (org, principal, _) in asked.iter() {
            assert_eq!(*org, self.t.w.org);
            assert_eq!(*principal, self.t.w.caller.principal_id);
        }
        Ok(asked.drain(..).map(|(_, _, access)| access).collect())
    }

    async fn get(
        &self,
        gate: Fixed,
        path: &str,
        headers: &[(&str, &str)],
    ) -> Result<Got, Box<dyn Error>> {
        let logged = Arc::new(Mutex::new(Vec::new()));
        let sink = logged.clone();
        let mut state = self.t.w.state(gate);
        state.commits = Arc::new(self.t.memory.clone());
        state.clock = self.clock.clone();
        state.failures = Arc::new(move |line| {
            if let Ok(mut l) = sink.lock() {
                l.push(format!("{} {}", line.code, line.cause.as_str()));
            }
        });
        let mut app = router(state).layer(Extension(self.t.w.caller));
        if let Some(caller) = &self.internal {
            app = app.layer(Extension(caller.clone()));
        }
        let uri = format!(
            "/iceberg/v1/{}/namespaces/n/tables/t{path}",
            self.t.w.prefix()
        );
        let mut request = Request::builder().method(Method::GET).uri(uri);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = app.oneshot(request.body(Body::empty())?).await?;
        let (status, headers) = (response.status(), response.headers().clone());
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        let logged = logged.lock().map_err(|e| e.to_string())?.clone();
        let got = Got {
            status,
            headers,
            body,
            logged,
        };
        // Whatever the answer: no log line, header or refusal holds a part of a key.
        assert!(!format!("{:?} {:?}", got.logged, got.headers).contains("canary"));
        if status != StatusCode::OK {
            assert!(!got.body.to_string().contains("canary"), "{}", got.body);
        }
        Ok(got)
    }

    /// The audit records, none of which holds a part of a key.
    async fn records(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let (records, events) = self.t.w.traces().await?;
        assert!(!format!("{records:?} {events:?}").contains("canary"));
        Ok(records
            .into_iter()
            .filter(|r| r.starts_with("table.read"))
            .collect())
    }
}

fn holder(kind: TokenKind) -> InternalCaller {
    InternalCaller::Token(TokenCaller {
        kind,
        holder_id: Uuid::new_v4(),
        workspace_id: Uuid::new_v4(),
        org_id: Uuid::new_v4(),
        workload: None,
        person_id: None,
        statement: None,
    })
}

fn every() -> Fixed {
    Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    }
}

#[tokio::test]
async fn a_load_has_a_key_only_for_a_client_that_asks() -> TestResult {
    let k = Keyed::new().await?;
    for headers in [&[][..], &[(DELEGATION, "remote-signing")]] {
        let got = k.get(readers(0), LOAD, headers).await?;
        assert_eq!(got.status, StatusCode::OK, "{}", got.body);
        assert_eq!(got.body["config"], json!({}));
        assert_eq!(got.header("cache-control"), None);
    }
    assert!(k.asked()?.is_empty());

    let got = k.get(readers(0), LOAD, &[DELEGATED]).await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(got.header("cache-control"), Some("private, no-cache"));
    assert_eq!(
        got.body["config"],
        json!({
            "s3.endpoint": "https://store.example.com",
            "s3.path-style-access": "true",
            "client.region": "eu-central-1",
            "s3.region": "eu-central-1",
            "s3.access-key-id": "canary-id",
            "s3.secret-access-key": SECRET,
            "s3.session-token": SESSION,
            "s3.session-token-expires-at-ms": "1800000900000",
        })
    );
    assert_eq!(k.asked()?, [Access::Read]);
    assert!(k.records().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_loads_key_does_what_the_caller_may() -> TestResult {
    let mut k = Keyed::new().await?;
    k.get(every(), LOAD, &[DELEGATED]).await?;
    assert_eq!(k.asked()?, [Access::ReadWrite]);
    k.get(readers(0), LOAD, &[DELEGATED]).await?;
    assert_eq!(k.asked()?, [Access::Read]);
    // Our engine asks for a writing key when it writes.
    for kind in [TokenKind::Compute, TokenKind::Statement] {
        k.internal = Some(holder(kind));
        k.get(every(), LOAD, &[DELEGATED]).await?;
        assert_eq!(k.asked()?, [Access::Read], "{kind:?}");
    }
    let got = k.get(every(), CREDENTIALS, &[WRITE]).await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(k.asked()?, [Access::ReadWrite]);
    // Nobody else of ours is the engine.
    for other in [
        holder(TokenKind::Collector),
        holder(TokenKind::Sandbox(Profile::Session)),
        InternalCaller::Program(ProgramCaller {
            program: Program::Dataplane,
            role: "default".to_owned(),
            install_id: Uuid::new_v4(),
        }),
    ] {
        k.internal = Some(other);
        k.get(every(), LOAD, &[DELEGATED]).await?;
        assert_eq!(k.asked()?, [Access::ReadWrite], "{:?}", k.internal);
    }
    Ok(())
}

/// Only our computes get a key for the store's own address; everybody else is a client, whatever listener they use.
#[tokio::test]
async fn a_key_is_for_a_compute_only_when_our_engine_asks() -> TestResult {
    let mut k = Keyed::new().await?;
    let cases = [
        (None, Asker::Client),
        (Some(holder(TokenKind::Compute)), Asker::Compute),
        (Some(holder(TokenKind::Statement)), Asker::Compute),
        (Some(holder(TokenKind::Collector)), Asker::Client),
        (
            Some(holder(TokenKind::Sandbox(Profile::Session))),
            Asker::Client,
        ),
    ];
    for (internal, asker) in cases {
        k.internal = internal;
        for (path, headers, times) in [(LOAD, &[DELEGATED][..], 2), (CREDENTIALS, &[], 1)] {
            k.get(every(), path, headers).await?;
            let askers = std::mem::take(&mut *k.keys.askers.lock().map_err(|e| e.to_string())?);
            assert_eq!(askers, vec![asker; times], "{path} {:?}", k.internal);
        }
    }
    Ok(())
}

#[tokio::test]
async fn load_credentials_answers_one_key_for_the_tables_folder() -> TestResult {
    let k = Keyed::new().await?;
    for (headers, access) in [
        (&[][..], Access::Read),
        (&[(ACCESS, "read")], Access::Read),
        (&[WRITE], Access::ReadWrite),
    ] {
        let got = k.get(every(), CREDENTIALS, headers).await?;
        assert_eq!(got.status, StatusCode::OK, "{}", got.body);
        assert_eq!(got.header("cache-control"), Some("no-store"));
        let keys = got.body["storage-credentials"]
            .as_array()
            .ok_or("no list")?;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0]["prefix"], json!(format!("{}/", k.t.location)));
        assert_eq!(keys[0]["config"]["s3.session-token"], json!(SESSION));
        assert_eq!(k.asked()?, [access]);
    }
    for value in ["admin", "read,write", ""] {
        let got = k.get(every(), CREDENTIALS, &[(ACCESS, value)]).await?;
        assert_eq!(got.status, StatusCode::BAD_REQUEST, "{value}: {}", got.body);
    }
    let twice = [(ACCESS, "read"), WRITE];
    let got = k.get(every(), CREDENTIALS, &twice).await?;
    assert_eq!(got.status, StatusCode::BAD_REQUEST, "{}", got.body);
    assert!(k.asked()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_key_needs_the_verb_of_its_access_and_a_refusal_is_recorded() -> TestResult {
    let k = Keyed::new().await?;
    let blind = || Fixed {
        verbs: all_but(Verb::Read),
        ..Fixed::default()
    };
    for (gate, path, headers) in [
        (blind(), LOAD, &[DELEGATED][..]),
        (blind(), CREDENTIALS, &[]),
        (blind(), CREDENTIALS, &[WRITE]),
        (readers(0), CREDENTIALS, &[WRITE]),
    ] {
        let got = k.get(gate, path, headers).await?;
        assert_eq!(got.status, StatusCode::FORBIDDEN, "{path} {}", got.body);
        assert_eq!(kind(&got.body), "ForbiddenException");
    }
    let read = "table.read denied table Acme.n.t READ";
    let write = "table.read denied table Acme.n.t WRITE";
    assert_eq!(k.records().await?, [read, read, read, write]);
    // A table the caller does not see has no key: the answer is as for an absent one, and the refusal is recorded.
    for headers in [&[][..], &[WRITE]] {
        let hidden = Fixed {
            hidden: BTreeSet::from(["t".to_owned()]),
            ..every()
        };
        let got = k.get(hidden, CREDENTIALS, headers).await?;
        assert_eq!(got.status, StatusCode::NOT_FOUND, "{}", got.body);
    }
    assert_eq!(k.records().await?, [read, read, read, write, read, write]);
    assert!(k.asked()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_system_catalog_gives_reading_keys_only() -> TestResult {
    let mut k = Keyed::new().await?;
    let mut tx = k.t.w.db.store.workspace(k.t.w.org, k.t.w.ws).await?;
    let system: Uuid = sqlx::query_scalar("SELECT id FROM catalogs WHERE kind = 'system'")
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("UPDATE schemas SET catalog_id = $1 WHERE catalog_id = $2")
        .bind(system)
        .bind(k.t.w.catalog)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    k.t.w.catalog = system;

    let got = k.get(every(), LOAD, &[DELEGATED]).await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(k.asked()?, [Access::Read]);
    let got = k.get(every(), CREDENTIALS, &[WRITE]).await?;
    assert_eq!(got.status, StatusCode::FORBIDDEN, "{}", got.body);
    assert!(k.asked()?.is_empty());
    assert_eq!(
        k.records().await?,
        ["table.read denied table system.n.t WRITE"]
    );
    Ok(())
}

#[tokio::test]
async fn a_caller_that_a_policy_applies_to_gets_no_table_and_no_key() -> TestResult {
    let mut k = Keyed::new().await?;
    let policed = || Fixed {
        policed: vec![Uuid::now_v7()],
        ..every()
    };
    for internal in [None, Some(holder(TokenKind::Compute))] {
        k.internal = internal;
        for (path, headers) in [(LOAD, &[][..]), (LOAD, &[DELEGATED]), (CREDENTIALS, &[])] {
            let got = k.get(policed(), path, headers).await?;
            assert_eq!(got.status, StatusCode::FORBIDDEN, "{}", got.body);
            assert_eq!(got.class(), "KRISHIV_POLICY_REQUIRES_ENGINE");
        }
    }
    assert_eq!(k.records().await?.len(), 6);
    assert!(k.asked()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_key_that_is_not_cut_says_why_and_only_a_refusal_is_recorded() -> TestResult {
    let k = Keyed::new().await?;
    for (path, headers) in [(LOAD, &[DELEGATED][..]), (CREDENTIALS, &[WRITE])] {
        let before = k.records().await?.len();
        k.reply(Reply::Unavailable)?;
        let got = k.get(every(), path, headers).await?;
        assert_eq!(got.status, StatusCode::SERVICE_UNAVAILABLE, "{}", got.body);
        assert_eq!(got.class(), "KRISHIV_STORAGE_KEYS_UNAVAILABLE");
        assert_eq!(got.logged.len(), 1, "{:?}", got.logged);
        assert_eq!(k.records().await?.len(), before);

        k.reply(Reply::Refused)?;
        let got = k.get(every(), path, headers).await?;
        assert_eq!(got.status, StatusCode::FORBIDDEN, "{}", got.body);
        assert_eq!(got.class(), "KRISHIV_STORAGE_KEY_REFUSED");

        k.reply(Reply::TooMany)?;
        let got = k.get(every(), path, headers).await?;
        assert_eq!(got.status, StatusCode::TOO_MANY_REQUESTS, "{}", got.body);
        assert_eq!(got.header("retry-after"), Some("7"));

        let denied = "table.read denied table Acme.n.t WRITE";
        assert_eq!(k.records().await?[before..], [denied, denied]);
    }
    Ok(())
}

#[tokio::test]
async fn an_install_without_keys_answers_none() -> TestResult {
    let mut k = Keyed::new().await?;
    for fake in [true, false] {
        if fake {
            k.reply(Reply::None)?;
        } else {
            k.t.memory.keys = None;
        }
        let got = k.get(every(), LOAD, &[DELEGATED]).await?;
        assert_eq!(got.status, StatusCode::OK, "{}", got.body);
        assert_eq!(got.body["config"], json!({}));
        let etag = got.header("etag").ok_or("no ETag")?.to_owned();
        let again = [DELEGATED, ("if-none-match", etag.as_str())];
        let got = k.get(every(), LOAD, &again).await?;
        assert_eq!(got.status, StatusCode::NOT_MODIFIED);
        let got = k.get(every(), CREDENTIALS, &[]).await?;
        assert_eq!(got.status, StatusCode::OK, "{}", got.body);
        assert_eq!(got.body["storage-credentials"], json!([]));
    }
    Ok(())
}

#[tokio::test]
async fn a_304_is_given_only_while_the_clients_key_has_two_minutes_left() -> TestResult {
    let k = Keyed::new().await?;
    let got = k.get(readers(1), LOAD, &[DELEGATED]).await?;
    let etag = got.header("etag").ok_or("no ETag")?.to_owned();
    let again = [DELEGATED, ("if-none-match", etag.as_str())];
    k.asked()?;

    let got = k.get(readers(1), LOAD, &again).await?;
    assert_eq!(
        (got.status, got.body),
        (StatusCode::NOT_MODIFIED, Value::Null)
    );
    assert!(k.asked()?.is_empty());

    // Another right, `*`, and the same `ETag` without keys: each is a full answer.
    let got = k.get(readers(2), LOAD, &again).await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    let any = [DELEGATED, ("if-none-match", "*")];
    let got = k.get(readers(1), LOAD, &any).await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    let got = k.get(readers(1), LOAD, &again[1..]).await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(k.asked()?.len(), 2);

    // WRITE given while the client holds a key that reads: a full answer, with a key that writes.
    let writes = Fixed {
        verbs: all_verbs(),
        ..readers(2)
    };
    let got = k.get(writes, LOAD, &again).await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(k.asked()?, [Access::ReadWrite]);

    // READ taken away while the client holds a key: refused, not a 304.
    let blind = Fixed {
        verbs: vec![Verb::Use],
        ..readers(1)
    };
    let got = k.get(blind, LOAD, &again).await?;
    assert_eq!(got.status, StatusCode::FORBIDDEN, "{}", got.body);

    // The key ends 900 s after its cut. With under 120 s left there is never a 304.
    k.clock.advance(SignedDuration::from_secs(781));
    let got = k.get(readers(1), LOAD, &again).await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(
        got.body["config"]["s3.session-token-expires-at-ms"],
        json!("1800001681000")
    );
    assert_ne!(got.header("etag"), Some(etag.as_str()));
    Ok(())
}

#[tokio::test]
async fn a_load_that_fails_on_its_metadata_cuts_no_key() -> TestResult {
    let k = Keyed::new().await?;
    k.t.memory.files.lock().map_err(|e| e.to_string())?.clear();
    let got = k.get(every(), LOAD, &[DELEGATED]).await?;
    assert!(!got.status.is_success(), "{}", got.body);
    assert!(k.asked()?.is_empty());
    Ok(())
}
