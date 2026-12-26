// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J16 Governed access: governed tags and tag-based grants, time-bound grants; no masks or row filters in 0.2. Checkpoint: Sat 01-23.

use std::collections::HashMap;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use axum::body::{Body, Bytes};
use axum::extract::connect_info::ConnectInfo;
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, RouteTable};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::exchange_keys::OutboundExchangeKeys;
use krishiv_platform_identity::oidc_client::{Fetch, FetchFuture};
use krishiv_platform_identity::org::Named;
use krishiv_platform_identity::own::{self, OwnPrincipal};
use krishiv_platform_identity::routes::{self, AuthApi};
use krishiv_platform_identity::service_principal;
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::token_exchange::JWT_TYPE;
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_outbound::{OutboundError, Response};
use krishiv_platform_testkit::ManualClock;
use krishiv_platform_types::{JobId, OrgId, PersonId, PlatformId as _};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

use super::common::{CONSOLE_URL, Install, Step, pending};

const GITHUB: &str = "https://token.actions.githubusercontent.com";

/// The organization Acme, served, with the empty schema `main.sales` in its workspace.
struct Acme {
    install: Install,
    catalog: Uuid,
    schema: Uuid,
}

impl Acme {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let install = Install::start().await?;
        let (org, ws, asha) = (install.org, install.workspace, install.person);
        let (catalog, schema) = (Uuid::now_v7(), Uuid::now_v7());
        let mut tx = install.db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ($1, $2, $3, 'main', 'main', 'managed', $4, $4)",
        )
        .bind(org)
        .bind(ws)
        .bind(catalog)
        .bind(asha)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 'sales', 'sales', $5, $5)",
        )
        .bind(org)
        .bind(ws)
        .bind(schema)
        .bind(catalog)
        .bind(asha)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self {
            install,
            catalog,
            schema,
        })
    }

    async fn stop(self) -> Step {
        self.install.stop().await
    }

    /// An active person who is a member of the workspace and holds no role or grant in it.
    async fn person(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let key = name.to_lowercase();
        let mut tx = self.install.db.store.organization(self.install.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, 'person', $3, $4, $5, $5, 'active')",
        )
        .bind(self.install.org)
        .bind(id)
        .bind(name)
        .bind(&key)
        .bind(format!("{key}@example.com"))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = self
            .install
            .db
            .store
            .workspace(self.install.org, self.install.workspace)
            .await?;
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
        )
        .bind(self.install.org)
        .bind(self.install.workspace)
        .bind(id)
        .bind(self.install.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// An empty schema `main.<name>` of Asha's: its id.
    async fn another_schema(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let mut tx = self
            .install
            .db
            .store
            .workspace(self.install.org, self.install.workspace)
            .await?;
        sqlx::query(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, $5, $5, $6, $6)",
        )
        .bind(self.install.org)
        .bind(self.install.workspace)
        .bind(id)
        .bind(self.catalog)
        .bind(name)
        .bind(self.install.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A table `main.sales.<name>` of Asha's: its id.
    async fn table(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        self.table_in(self.schema, name).await
    }

    /// A table `<name>` of Asha's in `schema`: its id.
    async fn table_in(&self, schema: Uuid, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let mut tx = self
            .install
            .db
            .store
            .workspace(self.install.org, self.install.workspace)
            .await?;
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, $3, $4, 'table', 'relation', $5, $5, $6, $6)",
        )
        .bind(self.install.org)
        .bind(self.install.workspace)
        .bind(id)
        .bind(schema)
        .bind(name)
        .bind(self.install.person)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ($1, $2, $3, 'iceberg', $4, true, $5)",
        )
        .bind(self.install.org)
        .bind(self.install.workspace)
        .bind(id)
        .bind(format!("s3://b/{name}"))
        .bind(self.install.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A new personal `write` token of `person`.
    async fn token(&self, person: Uuid) -> Result<String, Box<dyn Error>> {
        let mut tx = self.install.db.store.organization(self.install.org).await?;
        let created = token::create(
            &mut tx,
            self.install.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: person,
                name: "cli",
                scope: TokenScope::Write,
                expiry: Expiry::Longest,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        tx.commit().await?;
        Ok(created.text.expose().to_owned())
    }

    /// One request under the workspace's path as the holder of `token`: the status and the JSON answer (`Null` when
    /// it has no body).
    async fn call(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let path = format!("/api/v1/w/{}{path}", self.install.ws);
        let answer = self.install.call(token, method, &path, body, None).await?;
        Ok((answer.status, answer.body))
    }
}

/// Creates the tag `key`: its id.
async fn tag(acme: &Acme, asha: &str, key: &str) -> Result<String, Box<dyn Error>> {
    let body = json!({ "key": key });
    let (status, made) = acme.call(asha, Method::POST, "/tags", Some(&body)).await?;
    assert_eq!(status, 201, "{made}");
    Ok(made["id"].as_str().ok_or("a tag without an id")?.to_owned())
}

/// Puts the tag on the table, or on its column.
async fn put_on(acme: &Acme, asha: &str, tag: &str, table: Uuid, column: Option<&str>) -> Step {
    let body = column.map_or_else(|| json!({}), |c| json!({ "column": c }));
    let path = format!("/objects/table/{table}/tags/{tag}");
    let (status, said) = acme.call(asha, Method::PUT, &path, Some(&body)).await?;
    assert_eq!(status, 200, "{said}");
    Ok(())
}

/// Grants `verb` on `object` to `grantee`.
async fn grant(acme: &Acme, asha: &str, object: &str, verb: &str, grantee: &str) -> Step {
    let body = json!({"object": object, "grantee": grantee, "verbs": [verb]});
    let (status, said) = acme
        .call(asha, Method::POST, "/grants", Some(&body))
        .await?;
    assert_eq!(status, 200, "{said}");
    Ok(())
}

/// Grants `READ` on the tag to `grantee`.
async fn grant_read(acme: &Acme, asha: &str, tag: &str, grantee: &str) -> Step {
    grant(acme, asha, &format!("tag/{tag}"), "READ", grantee).await
}

/// Grants `USE` on the catalog, and so on its schema, to `grantee`: a tag gives nothing above the table it is on.
async fn grant_use(acme: &Acme, asha: &str, grantee: &str) -> Step {
    let catalog = format!("catalog/{}", acme.catalog);
    grant(acme, asha, &catalog, "USE", grantee).await
}

/// Ravi, who may use the catalog and read nothing in it: its wire id and a token.
async fn ravi(acme: &Acme, asha: &str) -> Result<(String, String), Box<dyn Error>> {
    let id = acme.person("Ravi").await?;
    let wire = PersonId::from_uuid(id).to_string();
    grant_use(acme, asha, &wire).await?;
    Ok((wire, acme.token(id).await?))
}

/// The status the holder of `token` gets for the table.
async fn read(acme: &Acme, token: &str, table: Uuid) -> Result<StatusCode, Box<dyn Error>> {
    let path = format!("/objects/{table}");
    Ok(acme.call(token, Method::GET, &path, None).await?.0)
}

/// A grant on one job, made through the grants routes, opens that job and no other, and only for its verb.
#[tokio::test]
async fn a_grant_on_a_job_opens_that_job() -> Step {
    let acme = Acme::new().await?;
    let asha = acme.install.admin.clone();
    let ravi = acme.person("Ravi").await?;
    let token = acme.token(ravi).await?;
    let mut ids = Vec::new();
    for name in ["shared", "private"] {
        let body = json!({"name": name, "definition": {
            "tasks": [{"key": "load", "kind": "sql", "statements": ["SELECT 1"]}]
        }});
        let (status, made) = acme.call(&asha, Method::POST, "/jobs", Some(&body)).await?;
        assert_eq!(status, 201, "{made}");
        ids.push(made["id"].as_str().ok_or("a job without an id")?.to_owned());
    }
    let (status, page) = acme.call(&token, Method::GET, "/jobs", None).await?;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["items"], json!([]), "{page}");

    let wire = PersonId::from_uuid(ravi).to_string();
    grant(&acme, &asha, &format!("job/{}", ids[0]), "READ", &wire).await?;
    let (_, page) = acme
        .call(&token, Method::GET, "/jobs?shared=with_me", None)
        .await?;
    let items = page["items"].as_array().ok_or("no items")?;
    assert_eq!(items.len(), 1, "{page}");
    assert_eq!(items[0]["name"], "shared", "{page}");
    let (status, _) = acme
        .call(&token, Method::GET, "/jobs/private", None)
        .await?;
    assert_eq!(status, 404);
    let (status, _) = acme
        .call(&token, Method::POST, "/jobs/shared:run", None)
        .await?;
    assert_eq!(status, 403);
    grant(&acme, &asha, &format!("job/{}", ids[0]), "RUN", &wire).await?;
    let (status, run) = acme
        .call(&token, Method::POST, "/jobs/shared:run", None)
        .await?;
    assert_eq!(status, 202, "{run}");

    // Deleting the job deletes its grants.
    let id = ids[0].parse::<JobId>()?.as_uuid().to_string();
    assert!(grants_on(&acme, &id).await? > 0);
    let (status, gone) = acme
        .call(&asha, Method::DELETE, "/jobs/shared?cancel_runs=true", None)
        .await?;
    assert!(status.is_success(), "{gone}");
    assert_eq!(grants_on(&acme, &id).await?, 0);
    acme.stop().await
}

/// How many grant rows name `object`.
async fn grants_on(acme: &Acme, object: &str) -> Result<i64, Box<dyn Error>> {
    let (org, ws) = (acme.install.org, acme.install.workspace);
    let mut tx = acme.install.db.store.workspace(org, ws).await?;
    let count = sqlx::query_scalar(
        "SELECT count(*) FROM grants WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3",
    )
    .bind(org)
    .bind(ws)
    .bind(object)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(count)
}

#[tokio::test]
async fn s01_a_tag_is_created() -> Step {
    let acme = Acme::new().await?;
    let asha = acme.install.admin.clone();
    let pii = tag(&acme, &asha, "pii").await?;
    let (status, read) = acme
        .call(&asha, Method::GET, &format!("/tags/{pii}"), None)
        .await?;
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["key"], "pii", "{read}");
    assert_eq!(read["owner"]["name"], "Asha Rao", "{read}");
    acme.stop().await
}

#[tokio::test]
async fn s02_a_tag_is_put_on_objects() -> Step {
    let acme = Acme::new().await?;
    let asha = acme.install.admin.clone();
    let orders = acme.table("orders").await?;
    let customers = acme.table("customers").await?;
    let pii = tag(&acme, &asha, "pii").await?;
    put_on(&acme, &asha, &pii, orders, None).await?;
    put_on(&acme, &asha, &pii, customers, Some("email")).await?;

    let (status, list) = acme
        .call(
            &asha,
            Method::GET,
            &format!("/tags/{pii}/assignments"),
            None,
        )
        .await?;
    assert_eq!(status, 200, "{list}");
    let mut on: Vec<_> = list["items"]
        .as_array()
        .ok_or("no items")?
        .iter()
        .map(|a| (a["object"].as_str(), a["column"].as_str()))
        .collect();
    on.sort_unstable();
    let (orders, customers) = (format!("table/{orders}"), format!("table/{customers}"));
    let mut expected = [
        (Some(orders.as_str()), None),
        (Some(customers.as_str()), Some("email")),
    ];
    expected.sort_unstable();
    assert_eq!(on, expected, "{list}");
    acme.stop().await
}

#[tokio::test]
async fn s03_a_tag_grant_reaches_the_objects() -> Step {
    let acme = Acme::new().await?;
    let asha = acme.install.admin.clone();
    let (ravi_id, ravi) = ravi(&acme, &asha).await?;
    let orders = acme.table("orders").await?;
    let customers = acme.table("customers").await?;
    let untagged = acme.table("payroll").await?;
    let by_column = acme.table("leads").await?;
    let pii = tag(&acme, &asha, "pii").await?;
    put_on(&acme, &asha, &pii, orders, None).await?;
    put_on(&acme, &asha, &pii, by_column, Some("email")).await?;
    assert_eq!(read(&acme, &ravi, orders).await?, 404);

    grant_read(&acme, &asha, &pii, &ravi_id).await?;
    assert_eq!(read(&acme, &ravi, orders).await?, 200);
    // An object tagged after the grant is reached too.
    assert_eq!(read(&acme, &ravi, customers).await?, 404);
    put_on(&acme, &asha, &pii, customers, None).await?;
    assert_eq!(read(&acme, &ravi, customers).await?, 200);
    // Not one without the tag, nor one that has it on a column only.
    assert_eq!(read(&acme, &ravi, untagged).await?, 404);
    assert_eq!(read(&acme, &ravi, by_column).await?, 404);
    acme.stop().await
}

/// No step of the journey: `READ` on a container, beside the tags.
#[tokio::test]
async fn a_read_grant_on_a_schema_or_catalog_reaches_what_is_added_later() -> Step {
    let acme = Acme::new().await?;
    let asha = acme.install.admin.clone();
    let (ravi_id, ravi) = ravi(&acme, &asha).await?;
    let hr = acme.another_schema("hr").await?;
    let orders = acme.table("orders").await?;
    let payroll = acme.table_in(hr, "payroll").await?;
    assert_eq!(read(&acme, &ravi, orders).await?, 404);

    let sales = format!("schema/{}", acme.schema);
    grant(&acme, &asha, &sales, "READ", &ravi_id).await?;
    let later = acme.table("later").await?;
    assert_eq!(read(&acme, &ravi, orders).await?, 200);
    assert_eq!(read(&acme, &ravi, later).await?, 200);
    // Not a table of another schema, until the catalog of both is granted.
    assert_eq!(read(&acme, &ravi, payroll).await?, 404);
    let main = format!("catalog/{}", acme.catalog);
    grant(&acme, &asha, &main, "READ", &ravi_id).await?;
    assert_eq!(read(&acme, &ravi, payroll).await?, 200);
    let bonuses = acme.table_in(hr, "bonuses").await?;
    assert_eq!(read(&acme, &ravi, bonuses).await?, 200);
    acme.stop().await
}

#[tokio::test]
async fn s04_removing_the_tag_removes_access() -> Step {
    let acme = Acme::new().await?;
    let asha = acme.install.admin.clone();
    let (ravi_id, ravi) = ravi(&acme, &asha).await?;
    let orders = acme.table("orders").await?;
    let customers = acme.table("customers").await?;
    let pii = tag(&acme, &asha, "pii").await?;
    grant_read(&acme, &asha, &pii, &ravi_id).await?;
    for table in [orders, customers] {
        put_on(&acme, &asha, &pii, table, None).await?;
        assert_eq!(read(&acme, &ravi, table).await?, 200);
    }

    let path = format!("/objects/table/{orders}/tags/{pii}");
    let (status, said) = acme.call(&asha, Method::DELETE, &path, None).await?;
    assert_eq!(status, 204, "{said}");
    assert_eq!(read(&acme, &ravi, orders).await?, 404);
    assert_eq!(read(&acme, &ravi, customers).await?, 200);
    acme.stop().await
}

#[test]
#[ignore = "ID-1"]
fn s05_a_time_bound_grant_ends() -> Step {
    pending(
        "ID-1",
        "a time-bound grant works until its end and not after",
    )
}

#[tokio::test]
async fn s06_no_grant_is_not_found() -> Step {
    let acme = Acme::new().await?;
    let asha = acme.install.admin.clone();
    let (_, ravi) = ravi(&acme, &asha).await?;
    let orders = acme.table("orders").await?;
    let pii = tag(&acme, &asha, "pii").await?;
    put_on(&acme, &asha, &pii, orders, None).await?;
    assert_eq!(read(&acme, &asha, orders).await?, 200);

    // The answer for a table Ravi may not see is that of one that does not exist.
    let (hidden, body) = acme
        .call(&ravi, Method::GET, &format!("/objects/{orders}"), None)
        .await?;
    let (absent, none) = acme
        .call(
            &ravi,
            Method::GET,
            &format!("/objects/{}", Uuid::now_v7()),
            None,
        )
        .await?;
    assert_eq!(
        (hidden, absent),
        (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND),
        "{body} {none}"
    );
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    for field in ["code", "message"] {
        assert_eq!(body["error"][field], none["error"][field], "{body} {none}");
    }

    // The same without tags: a principal with no grant has nothing, and a plain grant is what changes that.
    let (outsider, token) = acme.install.service_principal("outsider").await?;
    let (status, said) = acme
        .call(&token, Method::GET, "/saved-queries", None)
        .await?;
    assert_eq!(status, 404, "{said}");
    let workspace = format!("workspace/{}", acme.install.ws);
    let asked = json!({ "principal": outsider, "verb": "USE", "object": workspace });
    for allowed in [false, true] {
        let (status, said) = acme
            .call(&asha, Method::POST, "/access:explain", Some(&asked))
            .await?;
        assert_eq!(status, 200, "{said}");
        assert_eq!(said["allowed"], allowed, "{said}");
        if !allowed {
            grant(&acme, &asha, &workspace, "USE", &outsider).await?;
        }
    }
    acme.stop().await
}

#[tokio::test]
async fn s07_changes_are_audited() -> Step {
    let acme = Acme::new().await?;
    let asha = acme.install.admin.clone();
    let ravi = PersonId::from_uuid(acme.person("Ravi").await?);
    let orders = acme.table("orders").await?;
    let pii = tag(&acme, &asha, "pii").await?;
    grant_read(&acme, &asha, &pii, &ravi.to_string()).await?;
    put_on(&acme, &asha, &pii, orders, None).await?;
    let taken = json!({"object": format!("tag/{pii}"), "grantee": ravi, "verbs": ["READ"]});
    for (path, body) in [
        (format!("/objects/table/{orders}/tags/{pii}"), None),
        ("/grants".to_owned(), Some(&taken)),
        (format!("/tags/{pii}"), None),
    ] {
        let (status, said) = acme.call(&asha, Method::DELETE, &path, body).await?;
        assert_eq!(status, 204, "{path}: {said}");
    }

    let person = PersonId::from_uuid(acme.install.person).to_string();
    for action in [
        "tag.create",
        "grant.create",
        "tag.assign",
        "tag.unassign",
        "grant.delete",
        "tag.delete",
    ] {
        let path = format!("/audit?action={action}");
        let (status, found) = acme.call(&asha, Method::GET, &path, None).await?;
        assert_eq!(status, 200, "{found}");
        let items = found["items"].as_array().ok_or("no items")?;
        assert_eq!(items.len(), 1, "{action}: {found}");
        assert_eq!(items[0]["principal"]["id"], person, "{action}: {found}");
        assert_eq!(items[0]["outcome"], "allowed", "{action}: {found}");
    }
    acme.stop().await
}

/// GitHub's token issuer, answered from memory by URL: the exchange never reaches the network.
#[derive(Debug)]
struct Issuer(HashMap<String, String>);

impl Fetch for Issuer {
    fn fetch(&self, request: krishiv_platform_outbound::Request) -> FetchFuture<'_> {
        Box::pin(async move {
            let body = self
                .0
                .get(&request.url)
                .ok_or_else(|| OutboundError::Connect("no such address".to_owned()))?;
            Ok(Response {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                body: Bytes::from(body.clone()),
                url: url::Url::parse(&request.url)
                    .map_err(|e| OutboundError::BadUrl(e.to_string()))?,
            })
        })
    }
}

/// The issuer that signs with `pair`.
fn issuer(pair: &EcdsaKeyPair) -> Issuer {
    let point = pair.public_key().as_ref();
    let key = json!({"kty": "EC", "crv": "P-256", "kid": "k1", "alg": "ES256", "use": "sig",
                     "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..65])});
    let jwks = format!("{GITHUB}/.well-known/jwks");
    let discovery = json!({"issuer": GITHUB, "jwks_uri": jwks}).to_string();
    Issuer(HashMap::from([
        (
            format!("{GITHUB}/.well-known/openid-configuration"),
            discovery,
        ),
        (jwks, json!({ "keys": [key] }).to_string()),
    ]))
}

/// The claims as a signed ES256 token.
fn sign(pair: &EcdsaKeyPair, claims: &Value) -> Result<String, Box<dyn Error>> {
    let header = json!({"alg": "ES256", "kid": "k1", "typ": "JWT"});
    let input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string()),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let signature = pair.sign(&SystemRandom::new(), input.as_bytes())?;
    Ok(format!(
        "{input}.{}",
        URL_SAFE_NO_PAD.encode(signature.as_ref())
    ))
}

/// `POST /auth/token` on the sign-in routes over the served database, with `issuer` in place of the network (`serve`
/// has no setting for that).
async fn exchange(
    acme: &Acme,
    issuer: Issuer,
    now: Timestamp,
    body: &Value,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let clock = Arc::new(ManualClock::at(now));
    let api = AuthApi::new(
        acme.install.db.store.clone(),
        "console.krishiv.test",
        "0.1.0",
    )
    .with_origin(CONSOLE_URL)
    .with_clock(clock.clone())
    .with_exchange_keys(Arc::new(OutboundExchangeKeys::new(Arc::new(issuer), clock)));
    let mut entries = routes::entries();
    entries.extend(own::entries());
    let table = RouteTable::new(entries).map_err(|p| format!("the table is valid: {p:?}"))?;
    let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
        .access(Arc::new(OwnPrincipal))
        .authenticate(axum::middleware::from_fn_with_state(
            api.clone(),
            authenticate,
        ));
    let frame = FrameConfig {
        allowed_origins: vec![HeaderValue::from_static(CONSOLE_URL)],
        ..FrameConfig::default()
    };
    let app = own::mount(routes::mount(router)?)?.finish(api, frame)?;
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/token")
        .header(header::USER_AGENT, "journey/1")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(SocketAddr::from(([203, 0, 113, 1], 50_000))))
        .body(Body::from(body.to_string()))?;
    let response = app.oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

/// The issued token is used against the served platform: it reads what the service principal was granted, and
/// nothing more.
#[tokio::test]
async fn s08_a_github_token_is_exchanged() -> Step {
    let acme = Acme::new().await?;
    let asha = acme.install.admin.clone();
    let orders = acme.table("orders").await?;
    let payroll = acme.table("payroll").await?;
    let mut tx = acme.install.db.store.organization(acme.install.org).await?;
    let named = Named {
        name: "deployer".to_owned(),
    };
    let deployer = service_principal::create(&mut tx, acme.install.org, &named)
        .await?
        .map_err(|r| format!("made: {r:?}"))?
        .id;
    let made_us: i64 = sqlx::query_scalar(
        "INSERT INTO trust_rules (org_id, id, principal_id, provider, issuer, claims, scope, created_by) \
         VALUES ($1, $2, $3, 'github', $4, $5, 'read', $6) \
         RETURNING (extract(epoch FROM created_at) * 1000000)::bigint",
    )
    .bind(acme.install.org)
    .bind(Uuid::new_v4())
    .bind(deployer.as_uuid())
    .bind(GITHUB)
    .bind(json!({"repository": "acme/app"}))
    .bind(acme.install.person)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    // Its role in the workspace, and the grants.
    let binding = format!("/role-bindings/{deployer}");
    let (status, said) = acme
        .call(
            &asha,
            Method::PUT,
            &binding,
            Some(&json!({"roles": ["viewer"]})),
        )
        .await?;
    assert_eq!(status, 200, "{said}");
    grant_use(&acme, &asha, &deployer.to_string()).await?;
    let pii = tag(&acme, &asha, "pii").await?;
    put_on(&acme, &asha, &pii, orders, None).await?;
    grant_read(&acme, &asha, &pii, &deployer.to_string()).await?;

    // Past the rule's own time, since a token from before the rule is refused.
    let now = Timestamp::from_microsecond(made_us)? + SignedDuration::from_secs(2);
    let audience = format!("{CONSOLE_URL}/org/{}", OrgId::from_uuid(acme.install.org));
    let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)?;
    let job = |repository: &str| {
        json!({"iss": GITHUB, "aud": audience, "sub": format!("repo:{repository}:ref:refs/heads/main"),
               "repository": repository, "event_name": "push", "ref": "refs/heads/main", "jti": "jti-1",
               "run_id": "42", "iat": now.as_second(), "exp": now.as_second() + 300})
    };
    let ask = |subject: &str| {
        json!({"grant_type": "urn:ietf:params:oauth:grant-type:token-exchange", "subject_token": subject,
               "subject_token_type": JWT_TYPE, "client_id": deployer.to_string(), "audience": audience})
    };
    let theirs = sign(&pair, &job("other/app"))?;
    let (status, said) = exchange(&acme, issuer(&pair), now, &ask(&theirs)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{said}");
    let ours = sign(&pair, &job("acme/app"))?;
    let (status, said) = exchange(&acme, issuer(&pair), now, &ask(&ours)).await?;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert_eq!(said["scope"], "read", "{said}");
    let issued = said["access_token"].as_str().ok_or("no token")?;

    assert_eq!(read(&acme, issued, orders).await?, 200);
    assert_eq!(read(&acme, issued, payroll).await?, 404);
    let (status, said) = acme
        .call(
            issued,
            Method::POST,
            "/tags",
            Some(&json!({"key": "other"})),
        )
        .await?;
    assert_eq!(status, 403, "{said}");
    acme.stop().await
}

#[test]
#[ignore = "PG-2"]
fn s09_the_console_edits_tags_and_grants() -> Step {
    pending("PG-2", "the console edits tags and time-bound grants")
}

#[test]
#[ignore = "PG-2"]
fn s10_the_console_explains_access() -> Step {
    pending(
        "PG-2",
        "the console lists who can reach a table and through which grant",
    )
}
