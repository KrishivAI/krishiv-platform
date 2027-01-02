// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A PostgreSQL table read in place, end to end: a real engine told of the foreign catalog `crm` asks the listener for
//! its schemas and for each read, and reads a real database over TLS with the password of the grant. The data plane,
//! which would list the database, is this test's own loop over the production routes.
//!
//! The database is the one that `.github/scripts/foreign-postgres.sh` starts. By hand:
//!
//! ```text
//! KRISHIV_PLATFORM_TEST_ENGINE=<krishiv binary with the feature catalog-postgres> \
//!     .github/scripts/foreign-postgres.sh \
//!     cargo nextest run -p platformd --run-ignored only -E 'test(real_engine_tests::foreign_reads)'
//! ```

use std::error::Error;
use std::path::Path;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use krishiv_platform_api::internal::{InternalAuth, InternalCaller, Program, ProgramCaller};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, RouteTable};
use krishiv_platform_catalog::api::browse::compute::ForeignReads;
use krishiv_platform_catalog::connections::external::{self, External};
use krishiv_platform_catalog::iceberg::commit::route::Commits;
use krishiv_platform_secrets::file_root::create_root_key_file;
use krishiv_platform_secrets::{Binding, SecretId, SecretValue, insert_secret, rotate_secret};
use krishiv_platform_store::Store;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::ApiError;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

use super::writes::{failure, succeeds};
use super::{Lab, TestResult};
use crate::connection_secrets::RootConnectionSecrets;
use crate::root_key::{RootKeyFiles, RootKeys};
use crate::trash::browse_routes;

/// The role of the database that reads, and its password: `foreign-postgres.sh` makes them.
const READER: &str = "krishiv_ro";
const PASSWORD: &str = "marker-password";
/// A password that the database refuses.
const WRONG: &str = "marker-of-a-wrong-one";

/// What the platform of a [`Lab`] has for foreign catalogs.
pub(super) struct Foreign {
    pub(super) reads: ForeignReads,
    keys: Arc<RootKeys>,
    /// The routes from which the data plane takes its tasks.
    dataplane: Router,
}

/// The data plane's program, in the role that lists databases.
#[derive(Debug)]
struct Dataplane;

impl InternalAuth for Dataplane {
    fn caller(&self, _request: &Request) -> Result<InternalCaller, ApiError> {
        Ok(InternalCaller::Program(ProgramCaller {
            program: Program::Dataplane,
            role: "external".to_owned(),
            install_id: Uuid::nil(),
        }))
    }
}

impl Foreign {
    /// Over `store`, with a new root key in `folder`, which is its owner's only.
    pub(super) fn new(
        store: &Store,
        files: Arc<dyn Commits>,
        folder: &Path,
    ) -> Result<Self, Box<dyn Error>> {
        let current = folder.join("root");
        create_root_key_file(&current)?;
        let files_of_keys = RootKeyFiles {
            current,
            old: Vec::new(),
        };
        let keys = Arc::new(RootKeys::new(
            store.clone(),
            files_of_keys,
            Arc::new(Metrics::new()),
        ));
        let secrets = Arc::new(RootConnectionSecrets::new(Some(Arc::clone(&keys))));
        let browse = browse_routes(store.clone(), files);
        let external = External::new(store.clone(), secrets.clone())
            .with_wait(Duration::ZERO)
            .with_listings(browse.listings());
        let table = RouteTable::new(external::entries()).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::internal(table, Listener::ProgramInternal, Arc::new(Dataplane))?;
        Ok(Self {
            reads: ForeignReads::new(browse, secrets),
            keys,
            dataplane: external::mount(router, &external)?.finish((), FrameConfig::default())?,
        })
    }
}

/// The answer of the data plane's route `path` to `body`.
async fn told(
    dataplane: &Router,
    path: &str,
    body: &Value,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = Request::post(format!("/internal/v1/external/{path}"))
        .header("content-type", "application/json")
        .header("user-agent", "krishiv-dataplane/test")
        .body(Body::from(body.to_string()))?;
    let answer = dataplane.clone().oneshot(request).await?;
    let status = answer.status();
    let bytes = to_bytes(answer.into_body(), 1 << 20).await?;
    if bytes.is_empty() {
        return Ok((status, Value::Null));
    }
    Ok((status, serde_json::from_slice(&bytes)?))
}

/// What the data plane finds in the database `crm` of `foreign-postgres.sh`.
fn listed() -> Value {
    let column = |name: &str, data_type: &str| json!({"name": name, "data_type": data_type, "nullable": true});
    let table = |name: &str, kind: &str, rows: u32, columns: Value| json!({"name": name, "kind": kind, "estimated_rows": rows, "columns": columns});
    json!([{"name": "public", "tables": [
        table("orders", "table", 2, json!([
            column("id", "integer"), column("customer", "text"), column("total", "numeric(10,2)")])),
        table("dies", "view", 200_000, json!([column("i", "integer"), column("gone", "boolean")])),
        table("private", "table", 1, json!([column("i", "integer")])),
    ]}])
}

/// Lists the database whenever the platform asks for it, as long as `work` runs.
async fn while_listed<T>(
    dataplane: &Router,
    work: impl Future<Output = Result<T, Box<dyn Error>>>,
) -> Result<T, Box<dyn Error>> {
    let instance = json!({"instance": "one"});
    let serve = async {
        loop {
            let (status, task) = told(dataplane, "tasks:claim", &instance).await?;
            if status == StatusCode::NO_CONTENT {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            let id = task["task"]
                .as_str()
                .ok_or_else(|| format!("claim: {status} {task}"))?;
            let (status, target) =
                told(dataplane, &format!("tasks/{id}:resolve"), &instance).await?;
            if status != StatusCode::OK || target["database"] != "crm" {
                // Without the answer's body, which has the password.
                return Err::<std::convert::Infallible, Box<dyn Error>>(
                    format!("resolve: {status}").into(),
                );
            }
            let report = json!({"instance": "one", "schemas": listed()});
            let (status, said) = told(dataplane, &format!("tasks/{id}:listing"), &report).await?;
            if status != StatusCode::NO_CONTENT {
                return Err(format!("listing: {status} {said}").into());
            }
        }
    };
    tokio::select! {
        done = work => done,
        Err(error) = serve => Err(error),
    }
}

/// A lab with the foreign catalog `crm` over the script's database, and the id of its secret and of the catalog.
async fn lab_with_a_database() -> Result<(Lab, SecretId, Uuid), Box<dyn Error>> {
    let port: u16 = std::env::var("KRISHIV_PLATFORM_TEST_FOREIGN_PORT")
        .map_err(|_| "start the test through .github/scripts/foreign-postgres.sh")?
        .parse()?;
    let lab = Lab::assembled(&["lab"], false, false, true).await?;
    lab.post("/namespaces", &json!({"namespace": ["n"]}))
        .await?;
    let foreign = lab.foreign.as_ref().ok_or("no foreign catalogs")?;
    let secrets = foreign.keys.secrets().await?.ok_or("no root key")?;
    let active = secrets.ensure_active(lab.org).await?;
    let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
    let secret: Uuid = sqlx::query_scalar(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by) \
         SELECT $1, $2, gen_random_uuid(), id, 'secret', 'secret', 'pg', 'pg', $3, $3 \
         FROM schemas WHERE workspace_id = $2 AND name = 'n' RETURNING id",
    )
    .bind(lab.org)
    .bind(lab.ws)
    .bind(lab.asha)
    .fetch_one(&mut *tx)
    .await?;
    let secret = SecretId {
        workspace: lab.ws,
        secret,
        by: lab.asha,
    };
    let value = SecretValue::from_zeroizing(PASSWORD.as_bytes().to_vec().into());
    assert!(insert_secret(&mut tx, &active, secret, &Binding::Generic, &value).await?);
    let options = json!({"host": "localhost", "port": port, "database": "crm", "user": READER});
    let connection: Uuid = sqlx::query_scalar(
        "INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, options, secret_refs, owner_id, \
                                  created_by, database_identity, read_default) \
         VALUES ($1, $2, gen_random_uuid(), 'shop', 'shop', 'postgres', $3::jsonb, $4::jsonb, $5, $5, 'shop', true) \
         RETURNING id",
    )
    .bind(lab.org)
    .bind(lab.ws)
    .bind(options.to_string())
    .bind(json!({"password": secret.secret}).to_string())
    .bind(lab.asha)
    .fetch_one(&mut *tx)
    .await?;
    let catalog: Uuid = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, connection_id, owner_id, created_by, \
                               options) \
         VALUES ($1, $2, gen_random_uuid(), 'crm', 'crm', 'foreign', $3, $4, $4, '{\"database\": \"crm\"}'::jsonb) \
         RETURNING id",
    )
    .bind(lab.org)
    .bind(lab.ws)
    .bind(connection)
    .bind(lab.asha)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((lab, secret, catalog))
}

/// Gives the connection's secret the value `text`.
async fn rotate(lab: &Lab, secret: SecretId, text: &str) -> TestResult {
    let foreign = lab.foreign.as_ref().ok_or("no foreign catalogs")?;
    let secrets = foreign.keys.secrets().await?.ok_or("no root key")?;
    let active = secrets.ensure_active(lab.org).await?;
    let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
    let value = SecretValue::from_zeroizing(text.as_bytes().to_vec().into());
    let made = rotate_secret(&mut tx, &active, secret, &Binding::Generic, &value).await?;
    assert!(made.is_some(), "the secret is gone");
    tx.commit().await?;
    Ok(())
}

/// Gives `who` the right `verb` on `object`, an object of a foreign catalog.
async fn give(lab: &Lab, who: Uuid, verb: &str, kind: &str, object: &str) -> TestResult {
    let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
    sqlx::query(
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, '', $6, $7)",
    )
    .bind(lab.org)
    .bind(lab.ws)
    .bind(kind)
    .bind(object)
    .bind(verb)
    .bind(who)
    .bind(lab.asha)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Runs `text` as `who`: it fails with `class` and says `says`. What the person is told names no credential.
async fn fails(lab: &Lab, who: Uuid, text: &str, class: &str, says: &str) -> TestResult {
    let end = lab.writing(who, text).await?;
    let f = failure(end).map_err(|e| format!("{text}: {e}\n{}", lab.log()))?;
    if f.class != class || !f.message.contains(says) {
        let (got, message, log) = (&f.class, &f.message, lab.log());
        return Err(
            format!("{text}: expected {class} with {says}, got {got}: {message}\n{log}").into(),
        );
    }
    for hidden in [PASSWORD, WRONG, READER, "localhost", "127.0.0.1"] {
        assert!(!f.message.contains(hidden), "{hidden}: {}", f.message);
    }
    Ok(())
}

const ORDERS: &str = "SELECT assert_true(count(*) = 2 AND sum(total) = 10.50 AND max(customer) = 'Asha') \
                      FROM crm.public.orders";

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and foreign-postgres.sh"]
async fn a_postgres_table_is_read_in_place_within_each_person_s_grants() -> TestResult {
    let (lab, secret, catalog) = lab_with_a_database().await?;
    let (lab, asha) = (&lab, lab.asha);
    let dataplane = lab
        .foreign
        .as_ref()
        .ok_or("no foreign catalogs")?
        .dataplane
        .clone();
    let work = async {
        succeeds(lab, asha, ORDERS).await?;
        succeeds(
            lab,
            asha,
            "SELECT assert_true(count(*) = 1) FROM crm.public.orders WHERE id = 1",
        )
        .await?;

        // Ben holds nothing: the table looks as one that does not exist, until he may read it.
        let ben = lab.person("ben").await?;
        let absent = "TABLE_OR_VIEW_NOT_FOUND";
        fails(lab, ben, ORDERS, absent, "`orders`").await?;
        give(lab, ben, "USE", "foreign_catalog", &catalog.to_string()).await?;
        fails(lab, ben, ORDERS, absent, "`orders`").await?;
        let orders = format!("{catalog}/public/orders");
        give(lab, ben, "READ", "table", &orders).await?;
        succeeds(lab, ben, ORDERS).await?;
        let other = "SELECT count(*) FROM crm.public.dies";
        fails(lab, ben, other, absent, "`dies`").await?;

        // What the database refuses, and a session it ends in the middle of the rows.
        let failed = "KRISHIV_CATALOG_FAILURE";
        let private = "SELECT count(i) FROM crm.public.private";
        fails(lab, asha, private, failed, "may not read this table").await?;
        let dies = "SELECT count(gone) FROM crm.public.dies";
        let lost = "the read failed in the database or on the way to it";
        fails(lab, asha, dies, failed, lost).await?;
        rotate(lab, secret, WRONG).await?;
        let refused = "the database refused the connection's user or password";
        fails(lab, asha, ORDERS, failed, refused).await?;
        // None of the failures stays with the engine.
        rotate(lab, secret, PASSWORD).await?;
        succeeds(lab, ben, ORDERS).await
    };
    while_listed(&dataplane, work).await?;

    // Every read gave its place back. The engine says so after the statement has its answer.
    let mut open = 1;
    for _ in 0..100 {
        let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
        open = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM connection_tasks WHERE workspace_id = $1 AND kind = 'read' AND ended_at IS NULL",
        )
        .bind(lab.ws)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        if open == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(open, 0, "reads that kept their place\n{}", lab.log());

    let refusals = lab.refusals.lock().unwrap_or_else(PoisonError::into_inner);
    for (place, text) in [("log", lab.log()), ("refusals", refusals.join("\n"))] {
        for password in [PASSWORD, WRONG] {
            assert!(!text.contains(password), "a password is in the {place}");
        }
    }
    Ok(())
}
