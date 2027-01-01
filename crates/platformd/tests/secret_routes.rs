// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The secrets' routes as `platformd` serves them, over a real root key file: a value goes in, is read back only
//! through the secrets store, and is in no answer, audit record or event.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::{Extension, Router};
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::DecisionCheck;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_catalog::api::browse::secrets::{SecretOf, SecretVault, VaultError, VaultKey};
use krishiv_platform_catalog::api::browse::{entries, mount_browse};
use krishiv_platform_catalog::api::secrets::Binding as Asked;
use krishiv_platform_catalog::iceberg::commit::check::{Files, ReadError, ReadFuture};
use krishiv_platform_catalog::iceberg::commit::route::{
    CommitFacts, Commits, TableFiles, WriteError, WriteFuture,
};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_catalog::trash::BoxFuture;
use krishiv_platform_secrets::Binding;
use krishiv_platform_secrets::file_root::create_root_key_file;
use krishiv_platform_store::TenantTx;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{PlatformId, Secret, WorkspaceId};
use platformd::root_key::{RootKeyFiles, RootKeys};
use platformd::secret_vault::RootVault;
use platformd::trash::browse_routes;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;
type Answer = (u16, Option<String>, Value);

/// The secrets' routes read no table's files.
struct NoFiles;

impl Files for NoFiles {
    fn read<'a>(&'a self, _: &'a str, _: u64) -> ReadFuture<'a> {
        Box::pin(async { Err(ReadError::Missing) })
    }
}

impl TableFiles for NoFiles {
    fn put_new<'a>(&'a self, _: &'a str, _: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async { Err(WriteError::NotWritten("no file is written".to_owned())) })
    }
}

impl Commits for NoFiles {
    fn recheck(&self, _: Uuid, _: &Committer) -> Arc<dyn Recheck> {
        unreachable!("a secret's route commits nothing")
    }
    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        unreachable!("a secret's route commits nothing")
    }
    fn files(&self, _: Uuid, _: &Committer, _: &TableRow) -> Arc<dyn TableFiles> {
        Arc::new(NoFiles)
    }
    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        unreachable!("a secret's route makes no table")
    }
}

/// A vault whose first `stale` keys were replaced before their write, or one that refuses.
struct Turned {
    vault: RootVault,
    stale: AtomicUsize,
    refuses: bool,
}

/// A key that was replaced since it was taken: it writes nothing.
struct Old;

impl SecretVault for Turned {
    fn ready(&self, organization: Uuid) -> BoxFuture<'_, Result<Box<dyn VaultKey>, VaultError>> {
        Box::pin(async move {
            if self.refuses {
                return Err(VaultError::Refused);
            }
            let left = self
                .stale
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
            match left {
                Ok(_) => Ok(Box::new(Old) as Box<dyn VaultKey>),
                Err(_) => self.vault.ready(organization).await,
            }
        })
    }
}

impl VaultKey for Old {
    fn insert<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: SecretOf,
        _: &'a Asked,
        _: &'a Secret,
    ) -> BoxFuture<'a, Result<bool, VaultError>> {
        Box::pin(async { Ok(false) })
    }

    fn rotate<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: SecretOf,
        _: &'a Asked,
        _: &'a Secret,
    ) -> BoxFuture<'a, Result<bool, VaultError>> {
        Box::pin(async { Ok(false) })
    }
}

/// A workspace whose default catalog `main` with the schema `sales` is `boss`'s; `reader` is a plain member.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    boss: Uuid,
    reader: Uuid,
    catalog: Uuid,
    schema: Uuid,
    /// The install's root keys, in a file of `_dir`; `None` for an install without one.
    keys: Option<Arc<RootKeys>>,
    /// In place of the vault over `keys`.
    vault: Option<Arc<Turned>>,
    _dir: TempDir,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let [org, ws, boss, reader, catalog, schema] = std::array::from_fn(|_| Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    for (sql, name) in [
        (
            "INSERT INTO organizations (id, name, name_key) SELECT $1, $3, $3 WHERE $2::uuid IS NOT NULL",
            "o",
        ),
        (
            "INSERT INTO endpoint_labels (region, label) SELECT $3, $2::text WHERE $1::uuid IS NOT NULL",
            "local",
        ),
        (
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $2::text, 'local')",
            "a",
        ),
    ] {
        sqlx::query(sql)
            .bind(org)
            .bind(ws)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    for (id, name) in [(boss, "boss"), (reader, "reader")] {
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $3 || '@example.com', $3 || '@example.com')",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let dir = tempfile::tempdir()?;
    let current = dir.path().join("root.key");
    create_root_key_file(&current)?;
    let files = RootKeyFiles {
        current,
        old: Vec::new(),
    };
    let keys = RootKeys::new(db.store.clone(), files, Arc::new(Metrics::new()));
    let w = World {
        keys: Some(Arc::new(keys)),
        vault: None,
        _dir: dir,
        db,
        org,
        ws,
        boss,
        reader,
        catalog,
        schema,
    };
    let mut tx = w.db.store.workspace(org, ws).await?;
    for id in [boss, reader] {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    w.catalog(catalog, "main", "managed", Some("workspace"))
        .await?;
    w.schema(schema, catalog, "sales", None).await?;
    Ok(w)
}

impl World {
    async fn catalog(&self, id: Uuid, name: &str, kind: &str, role: Option<&str>) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, connection_id, owner_id, \
                                   created_by) \
             VALUES ($1, $2, $3, $4, $4, $5, $6, CASE $5 WHEN 'foreign' THEN $3 END, $7, $7)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(name)
        .bind(kind)
        .bind(role)
        .bind(self.boss)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn schema(
        &self,
        id: Uuid,
        catalog: Uuid,
        name: &str,
        personal: Option<Uuid>,
    ) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, personal_of, owner_id, \
                                  created_by) \
             VALUES ($1, $2, $3, $4, $5, $5, $6, coalesce($6, $7), $7)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(catalog)
        .bind(name)
        .bind(personal)
        .bind(self.boss)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A live object of `boss` in `schema`, with `ns` its name space.
    async fn object(
        &self,
        schema: Uuid,
        kind: &str,
        ns: &str,
        name: &str,
    ) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id = sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, lower($6), $7, $7) RETURNING id",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(schema)
        .bind(kind)
        .bind(ns)
        .bind(name)
        .bind(self.boss)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn grant(&self, to: Uuid, verb: &str, on: &str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, '', $6, $6)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(on)
        .bind(id.to_string())
        .bind(verb)
        .bind(to)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `USE` for `reader` on `main` and `sales`.
    async fn enter(&self) -> TestResult {
        self.grant(self.reader, "USE", "catalog", self.catalog)
            .await?;
        self.grant(self.reader, "USE", "schema", self.schema).await
    }

    fn app(&self, who: Uuid) -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
        let store = self.db.store.clone();
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(DecisionCheck::new(
                store.clone(),
                Arc::new(Cache::default()),
            )))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: who,
            }))
            .idempotency(Idempotency::new(store.clone(), Arc::new(SystemClock)))
            .denials(Denials::new(store.clone(), Arc::new(SystemClock)));
        let mut browse = browse_routes(store, Arc::new(NoFiles));
        if let Some(vault) = &self.vault {
            browse = browse.with_vault(Arc::clone(vault) as Arc<dyn SecretVault>);
        } else if let Some(keys) = &self.keys {
            browse = browse.with_vault(Arc::new(RootVault(Arc::clone(keys))));
        }
        Ok(mount_browse(router, &browse)?.finish((), FrameConfig::default())?)
    }

    /// From now on the first `stale` keys that a call takes were replaced before its write; or each is refused.
    fn turn(&mut self, stale: usize, refuses: bool) -> TestResult {
        let keys = self.keys.as_ref().ok_or("no root key")?;
        self.vault = Some(Arc::new(Turned {
            vault: RootVault(Arc::clone(keys)),
            stale: AtomicUsize::new(stale),
            refuses,
        }));
        Ok(())
    }

    /// `POST /secrets` of a generic secret `name` in `sales` with `value`.
    async fn make(&self, who: Uuid, name: &str, value: &str) -> Result<Answer, Box<dyn Error>> {
        let body = json!({
            "schema_id": self.schema, "name": name, "kind": "generic", "value": value,
        });
        self.write(who, "POST", "secrets", None, Some(&body)).await
    }

    /// The id of a new secret of `boss`.
    async fn made(&self, name: &str, value: &str) -> Result<Uuid, Box<dyn Error>> {
        let (status, _, body) = self.make(self.boss, name, value).await?;
        assert_eq!(status, 201, "{body}");
        id_in(&body)
    }

    async fn rotate(&self, who: Uuid, id: Uuid, body: Value) -> Result<Answer, Box<dyn Error>> {
        let path = format!("secrets/{id}:rotate");
        self.write(who, "POST", &path, None, Some(&body)).await
    }

    /// What the secrets store reads for `id` under `binding`.
    async fn value(&self, id: Uuid, binding: &Binding) -> Result<String, Box<dyn Error>> {
        let keys = self.keys.as_ref().ok_or("no root key")?;
        let secrets = keys.secrets().await?.ok_or("no secrets")?;
        let value = secrets.resolve(self.org, self.ws, id, binding).await?;
        Ok(String::from_utf8(value.expose().to_vec())?)
    }

    /// Every audit record, event and stored answer of a request, as text.
    async fn trail(&self) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let mut all = String::new();
        for sql in [
            "SELECT coalesce(string_agg(t::text, ' '), '') FROM audit_records t",
            "SELECT coalesce(string_agg(t::text, ' '), '') FROM outbox t",
            "SELECT coalesce(string_agg(t::text, ' '), '') FROM objects t",
            "SELECT coalesce(string_agg(t::text, ' '), '') FROM idempotency_keys t",
        ] {
            all += &sqlx::query_scalar::<_, String>(sql)
                .fetch_one(&mut *tx)
                .await?;
        }
        tx.rollback().await?;
        Ok(all)
    }

    async fn send(&self, who: Uuid, request: Request<Body>) -> Result<Answer, Box<dyn Error>> {
        let response = self.app(who)?.oneshot(request).await?;
        let status = response.status().as_u16();
        let tag = response
            .headers()
            .get("etag")
            .and_then(|t| t.to_str().ok())
            .map(str::to_owned);
        let bytes = to_bytes(response.into_body(), 1 << 22).await?;
        Ok((status, tag, serde_json::from_slice(&bytes)?))
    }

    async fn get(&self, who: Uuid, what: &str) -> Result<Answer, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let request = Request::get(format!("/api/v1/w/{ws}/{what}")).body(Body::empty())?;
        self.send(who, request).await
    }

    /// `GET`, which answers `200`.
    async fn ok(&self, who: Uuid, what: &str) -> Result<Value, Box<dyn Error>> {
        let (status, _, body) = self.get(who, what).await?;
        assert_eq!(status, 200, "{what}: {body}");
        Ok(body)
    }

    /// `method` on `path` under the workspace, with `If-Match: tag` and a JSON `body` when given.
    async fn write(
        &self,
        who: Uuid,
        method: &str,
        path: &str,
        tag: Option<&str>,
        body: Option<&Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/{path}"));
        if let Some(tag) = tag {
            request = request.header("if-match", tag);
        }
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))?,
            None => request.body(Body::empty())?,
        };
        self.send(who, request).await
    }

    /// `CREATE` of `kind` for `to` on the securable `id` of type `on`.
    async fn grant_create(&self, to: Uuid, kind: &str, on: &str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, 'CREATE', $5, $6, $6)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(on)
        .bind(id.to_string())
        .bind(kind)
        .bind(to)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The workspace role `viewer` for `who`.
    async fn viewer(&self, who: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'viewer', $3)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(who)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `action outcome` of every audit record, then `type seq` of every event.
    async fn traces(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let mut all: Vec<String> = sqlx::query_scalar(
            "SELECT action || ' ' || outcome FROM audit_records ORDER BY action, outcome",
        )
        .fetch_all(&mut *tx)
        .await?;
        all.extend(
            sqlx::query_scalar::<_, String>("SELECT type || ' ' || seq FROM outbox ORDER BY seq")
                .fetch_all(&mut *tx)
                .await?,
        );
        tx.rollback().await?;
        Ok(all)
    }
}

impl World {
    /// `outcome reason_class privilege object_kind object_id object_name` of the records of `action`, in their order.
    async fn records(&self, action: &str) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let all = sqlx::query_scalar(
            "SELECT concat_ws(' ', outcome, coalesce(reason_class, '-'), object_kind, coalesce(object_id, '-'), \
                              coalesce(object_name, '-')) \
             FROM audit_records WHERE action = $1 ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(all)
    }
}

fn id_in(body: &Value) -> Result<Uuid, Box<dyn Error>> {
    Ok(Uuid::try_parse(body["id"].as_str().ok_or("no id")?)?)
}

/// The `name` of each item of a list's answer.
fn names(body: &Value) -> Vec<&str> {
    body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["name"].as_str())
        .collect()
}

fn git(host: &str) -> Binding {
    Binding::GitCredential {
        host: host.to_owned(),
    }
}

#[tokio::test]
async fn a_value_goes_in_and_no_call_gives_it_back() -> TestResult {
    let w = world().await?;
    let body = json!({
        "schema_id": w.schema, "name": "Deploy_Key", "kind": "git_credential",
        "host": "Git.Example.com:443", "value": "first-hunter2", "comment": "of the build",
    });
    let (status, _, made) = w
        .write(w.boss, "POST", "secrets", None, Some(&body))
        .await?;
    assert_eq!(status, 201, "{made}");
    let id = id_in(&made)?;
    assert_eq!(made["name"], "Deploy_Key");
    assert_eq!(made["full_name"], "main.sales.Deploy_Key");
    assert_eq!(made["kind"], "git_credential");
    assert_eq!(made["host"], "git.example.com");
    assert_eq!(made["comment"], "of the build");
    assert_eq!(made["current_version"], 1);
    assert_eq!(w.value(id, &git("git.example.com")).await?, "first-hunter2");

    // The host stays when it is left out.
    let (status, _, turned) = w
        .rotate(w.boss, id, json!({"value": "second-hunter2"}))
        .await?;
    assert_eq!(status, 200, "{turned}");
    assert_eq!(turned["current_version"], 2);
    assert_eq!(turned["host"], "git.example.com");
    assert!(turned["rotated_at"].is_string(), "{turned}");
    assert_eq!(
        turned["version"].as_i64(),
        made["version"].as_i64().map(|v| v + 1)
    );
    assert_eq!(
        w.value(id, &git("git.example.com")).await?,
        "second-hunter2"
    );

    // Another host comes with a value of its own, and the old host reads nothing any more.
    let body = json!({"value": "third-hunter2", "host": "git.example.org"});
    let (status, _, moved) = w.rotate(w.boss, id, body).await?;
    assert_eq!((status, &moved["host"]), (200, &json!("git.example.org")));
    assert_eq!(w.value(id, &git("git.example.org")).await?, "third-hunter2");
    assert!(w.value(id, &git("git.example.com")).await.is_err());

    let mut said = vec![made, turned, moved];
    for what in [
        "secrets".to_owned(),
        format!("objects/{id}"),
        format!("schemas/{}/objects", w.schema),
    ] {
        said.push(w.ok(w.boss, &what).await?);
    }
    assert_eq!(names(&said[3]), ["Deploy_Key"]);
    let trail = w.trail().await?;
    assert!(trail.contains("Deploy_Key"), "the trail names the secret");
    let said = format!("{said:?}{trail}");
    assert!(!said.contains("hunter2"), "{said}");
    assert_eq!(
        w.traces().await?,
        [
            "secret.create allowed",
            "secret.rotate allowed",
            "secret.rotate allowed",
            "object.created 1",
            "object.altered 2",
            "object.altered 3",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_secret_is_made_by_who_may_create_one_there() -> TestResult {
    let w = world().await?;
    // The schema is absent for who does not see it, as one that is not there.
    let (hidden, _, one) = w.make(w.reader, "a", "v").await?;
    let body = json!({"schema_id": Uuid::new_v4(), "name": "a", "kind": "generic", "value": "v"});
    let (absent, _, two) = w
        .write(w.reader, "POST", "secrets", None, Some(&body))
        .await?;
    assert_eq!((hidden, absent), (404, 404));
    assert_eq!(one["error"]["message"], two["error"]["message"]);

    w.enter().await?;
    let (status, _, body) = w.make(w.reader, "a", "v").await?;
    assert_eq!(status, 403, "{body}");
    w.grant_create(w.reader, "secret", "schema", w.schema)
        .await?;
    let (status, _, body) = w.make(w.reader, "a", "v").await?;
    assert_eq!(status, 201, "{body}");
    let traces = w.traces().await?;
    assert!(
        traces.contains(&"secret.create denied".to_owned()),
        "{traces:?}"
    );
    // The maker owns it, so it may rotate it.
    let (status, ..) = w
        .rotate(w.reader, id_in(&body)?, json!({"value": "w"}))
        .await?;
    assert_eq!(status, 200);
    Ok(())
}

/// The organization's first key is made for the first secret, not for a call that is refused.
#[tokio::test]
async fn a_refused_write_makes_the_organization_no_key() -> TestResult {
    let w = world().await?;
    let keys = async || -> Result<i64, Box<dyn Error>> {
        let mut tx = w.db.store.organization(w.org).await?;
        Ok(sqlx::query_scalar("SELECT count(*) FROM org_keys")
            .fetch_one(&mut *tx)
            .await?)
    };
    let (status, ..) = w.make(w.reader, "a", "v").await?;
    assert_eq!(status, 404);
    let (status, ..) = w
        .rotate(w.boss, Uuid::new_v4(), json!({"value": "w"}))
        .await?;
    assert_eq!(status, 404);
    w.enter().await?;
    let (status, ..) = w.make(w.reader, "a", "v").await?;
    assert_eq!(status, 403);
    assert_eq!(keys().await?, 0);
    let id = w.made("a", "v").await?;
    assert_eq!(keys().await?, 1);
    assert_eq!(w.value(id, &Binding::Generic).await?, "v");
    Ok(())
}

#[tokio::test]
async fn a_secret_is_changed_only_by_who_manages_it() -> TestResult {
    let w = world().await?;
    let id = w.made("a", "v").await?;
    let path = format!("secrets/{id}");
    let patch = json!({"comment": "x"});
    let (status, ..) = w.rotate(w.reader, id, json!({"value": "w"})).await?;
    assert_eq!(status, 404);
    let (status, ..) = w
        .write(w.reader, "PATCH", &path, Some("\"1\""), Some(&patch))
        .await?;
    assert_eq!(status, 404);
    assert_eq!(names(&w.ok(w.reader, "secrets").await?), [""; 0]);

    w.enter().await?;
    w.grant(w.reader, "READ", "secret", id).await?;
    assert_eq!(names(&w.ok(w.reader, "secrets").await?), ["a"]);
    let (status, _, body) = w.rotate(w.reader, id, json!({"value": "w"})).await?;
    assert_eq!(status, 403, "{body}");
    let (status, _, body) = w
        .write(w.reader, "PATCH", &path, Some("\"1\""), Some(&patch))
        .await?;
    assert_eq!(status, 403, "{body}");
    assert_eq!(w.value(id, &Binding::Generic).await?, "v");
    let traces = w.traces().await?;
    for denied in ["secret.rotate denied", "secret.update denied"] {
        assert!(traces.contains(&denied.to_owned()), "{denied}: {traces:?}");
    }

    w.grant(w.reader, "MANAGE", "secret", id).await?;
    let (status, _, body) = w.rotate(w.reader, id, json!({"value": "w"})).await?;
    assert_eq!(status, 200, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_comment_changes_alone_and_only_at_the_version_that_was_read() -> TestResult {
    let w = world().await?;
    let id = w.made("a", "v").await?;
    let path = format!("secrets/{id}");
    let patch = |tag: Option<&'static str>, body: Value| {
        let (w, path) = (&w, &path);
        async move { w.write(w.boss, "PATCH", path, tag, Some(&body)).await }
    };
    let (status, tag, body) = patch(Some("\"1\""), json!({"comment": "new"})).await?;
    assert_eq!((status, tag.as_deref()), (200, Some("\"2\"")), "{body}");
    assert_eq!(
        (&body["comment"], &body["current_version"]),
        (&json!("new"), &json!(1))
    );
    let (status, ..) = patch(Some("\"1\""), json!({"comment": "late"})).await?;
    assert_eq!(status, 412);
    let (status, ..) = patch(Some("W/\"2\""), json!({"comment": "weak"})).await?;
    assert_eq!(status, 412);
    for body in [
        json!({"kind": "generic"}),
        json!({"host": "h", "comment": "x"}),
    ] {
        let (status, _, said) = patch(Some("\"2\""), body).await?;
        assert_eq!(status, 400);
        assert_eq!(
            said["error"]["class"], "KRISHIV_SECRET_BINDING_FIXED",
            "{said}"
        );
    }
    for body in [
        json!({"value": "x"}),
        json!([]),
        json!(["x"]),
        json!({"comment": 7}),
    ] {
        let (status, ..) = patch(Some("\"2\""), body).await?;
        assert_eq!(status, 400);
    }
    let (status, _, body) = patch(Some("\"2\""), json!({"comment": null})).await?;
    assert_eq!((status, &body["comment"]), (200, &Value::Null), "{body}");
    assert_eq!(w.value(id, &Binding::Generic).await?, "v");
    Ok(())
}

#[tokio::test]
async fn a_body_that_makes_no_secret_is_refused_before_anything_is_written() -> TestResult {
    let w = world().await?;
    let send = |more: Value| {
        let mut body = json!({"schema_id": w.schema, "name": "a", "kind": "generic", "value": "v"});
        if let (Some(body), Some(more)) = (body.as_object_mut(), more.as_object()) {
            body.extend(more.clone());
        }
        let w = &w;
        async move { w.write(w.boss, "POST", "secrets", None, Some(&body)).await }
    };
    for (more, status) in [
        (json!({"value": ""}), 400),
        (json!({"value": 90210777}), 400),
        (json!({"value": "x".repeat(64 * 1024 + 1)}), 413),
        (json!({"name": ""}), 400),
        (json!({"schema_id": "sales"}), 400),
        (json!({"kind": "password"}), 400),
        (json!({"host": "h"}), 400),
        (json!({"kind": "git_credential"}), 400),
        (
            json!({"kind": "git_credential", "host": "https://git.example.com"}),
            400,
        ),
        (json!({"extra": 1}), 400),
    ] {
        let what = more.to_string().chars().take(80).collect::<String>();
        let (got, _, said) = send(more).await?;
        assert_eq!(got, status, "{what}: {said}");
        assert!(!said.to_string().contains("90210777"), "{said}");
    }
    assert_eq!(names(&w.ok(w.boss, "secrets").await?), [""; 0]);
    let (status, _, body) = send(json!({"value": "x".repeat(64 * 1024)})).await?;
    assert_eq!(status, 201, "{body}");
    // The name is taken now, whatever its case.
    let (status, _, body) = send(json!({"name": "A"})).await?;
    assert_eq!(
        (status, &body["error"]["code"]),
        (409, &json!("conflict")),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_secret_that_is_none_is_absent_and_a_dropped_one_too() -> TestResult {
    let w = world().await?;
    let view = w.object(w.schema, "view", "relation", "v").await?;
    let (status, ..) = w.rotate(w.boss, view, json!({"value": "w"})).await?;
    assert_eq!(status, 404);
    let path = format!("secrets/{view}");
    let body = json!({"comment": "x"});
    let (status, ..) = w
        .write(w.boss, "PATCH", &path, Some("\"1\""), Some(&body))
        .await?;
    assert_eq!(status, 404);

    let id = w.made("a", "v").await?;
    let path = format!("objects/{id}");
    let (status, _, body) = w
        .write(w.boss, "DELETE", &path, Some("\"1\""), None)
        .await?;
    assert!((200..300).contains(&status), "{status} {body}");
    assert_eq!(names(&w.ok(w.boss, "secrets").await?), [""; 0]);
    let (status, ..) = w.rotate(w.boss, id, json!({"value": "w"})).await?;
    assert_eq!(status, 404);
    // Its name is free again.
    w.made("a", "v2").await?;
    Ok(())
}

#[tokio::test]
async fn a_foreign_catalog_takes_no_secret() -> TestResult {
    let w = world().await?;
    let (catalog, schema) = (Uuid::new_v4(), Uuid::new_v4());
    w.catalog(catalog, "lake", "foreign", None).await?;
    w.schema(schema, catalog, "raw", None).await?;
    let body = json!({"schema_id": schema, "name": "a", "kind": "generic", "value": "v"});
    let (status, _, said) = w
        .write(w.boss, "POST", "secrets", None, Some(&body))
        .await?;
    assert_eq!(status, 400, "{said}");
    Ok(())
}

#[tokio::test]
async fn the_list_goes_by_dotted_name_in_pages_and_filters() -> TestResult {
    let w = world().await?;
    let other = Uuid::new_v4();
    w.schema(other, w.catalog, "Ops", None).await?;
    for name in ["b", "a", "C"] {
        w.made(name, "v").await?;
    }
    let body = json!({
        "schema_id": other, "name": "z", "kind": "git_credential", "host": "h.example", "value": "v",
    });
    let (status, _, said) = w
        .write(w.boss, "POST", "secrets", None, Some(&body))
        .await?;
    assert_eq!(status, 201, "{said}");
    w.object(w.schema, "view", "relation", "no_secret").await?;

    // By the bytes: `Ops` before `sales`, `C` before `a`.
    assert_eq!(names(&w.ok(w.boss, "secrets").await?), ["z", "C", "a", "b"]);
    let mut seen = Vec::new();
    let mut next = Some("secrets?page_size=3".to_owned());
    let mut pages = 0;
    while let Some(what) = next {
        let page = w.ok(w.boss, &what).await?;
        seen.extend(names(&page).into_iter().map(str::to_owned));
        pages += 1;
        next = page["next_page_token"]
            .as_str()
            .map(|token| format!("secrets?page_size=3&page_token={token}"));
    }
    assert_eq!(
        (pages, seen),
        (2, ["z", "C", "a", "b"].map(str::to_owned).to_vec())
    );

    for (query, found) in [
        (format!("schema={other}"), vec!["z"]),
        (format!("schema={}", w.schema), vec!["C", "a", "b"]),
        (format!("schema={}", Uuid::new_v4()), vec![]),
        ("kind=git_credential".to_owned(), vec!["z"]),
        (format!("kind=generic&schema={other}"), vec![]),
    ] {
        let page = w.ok(w.boss, &format!("secrets?{query}")).await?;
        assert_eq!(names(&page), found, "{query}");
    }
    for query in ["schema=sales", "kind=table", "page_token=x", "name=a"] {
        let (status, _, said) = w.get(w.boss, &format!("secrets?{query}")).await?;
        assert_eq!(status, 400, "{query}: {said}");
    }
    // The token of one list opens no other.
    let page = w.ok(w.boss, "secrets?page_size=1").await?;
    let token = page["next_page_token"].as_str().ok_or("no token")?;
    let (status, ..) = w
        .get(
            w.boss,
            &format!("secrets?kind=generic&page_size=1&page_token={token}"),
        )
        .await?;
    assert_eq!(status, 400);
    Ok(())
}

#[tokio::test]
async fn without_a_root_key_a_write_says_so_only_to_who_may_do_it() -> TestResult {
    let mut w = world().await?;
    let id = w.made("a", "v").await?;
    w.keys = None;
    let (status, _, body) = w.make(w.boss, "b", "v").await?;
    assert_eq!(status, 503, "{body}");
    assert_eq!(
        body["error"]["class"], "KRISHIV_SECRET_KEY_UNAVAILABLE",
        "{body}"
    );
    let (status, ..) = w.rotate(w.boss, id, json!({"value": "w"})).await?;
    assert_eq!(status, 503);
    let (status, ..) = w.rotate(w.reader, id, json!({"value": "w"})).await?;
    assert_eq!(status, 404);
    w.enter().await?;
    let (status, ..) = w.make(w.reader, "b", "v").await?;
    assert_eq!(status, 403);
    // What needs no key works.
    assert_eq!(names(&w.ok(w.boss, "secrets").await?), ["a"]);
    let path = format!("secrets/{id}");
    let body = json!({"comment": "x"});
    let (status, ..) = w
        .write(w.boss, "PATCH", &path, Some("\"1\""), Some(&body))
        .await?;
    assert_eq!(status, 200);
    Ok(())
}

#[tokio::test]
async fn an_idempotency_key_keeps_nothing_of_a_value() -> TestResult {
    let w = world().await?;
    let ws = WorkspaceId::from_uuid(w.ws);
    let send = |path: String, body: Value| {
        let w = &w;
        async move {
            let request = Request::post(format!("/api/v1/w/{ws}/{path}"))
                .header("idempotency-key", "again")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))?;
            w.send(w.boss, request).await
        }
    };
    let body = json!({"schema_id": w.schema, "name": "a", "kind": "generic", "value": "hunter2"});
    let (status, _, made) = send("secrets".to_owned(), body.clone()).await?;
    assert_eq!(status, 201, "{made}");
    // The repeat runs as a call of its own, and so does another call under the same key.
    let (status, _, said) = send("secrets".to_owned(), body).await?;
    assert_eq!(
        (status, &said["error"]["code"]),
        (409, &json!("conflict")),
        "{said}"
    );
    let id = id_in(&made)?;
    for version in [2, 3] {
        let body = json!({"value": "hunter3"});
        let (status, _, said) = send(format!("secrets/{id}:rotate"), body).await?;
        assert_eq!(
            (status, &said["current_version"]),
            (200, &json!(version)),
            "{said}"
        );
    }
    let mut tx = w.db.store.organization(w.org).await?;
    let written: i64 = sqlx::query_scalar("SELECT count(*) FROM idempotency_keys")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(written, 0);
    Ok(())
}

#[tokio::test]
async fn a_key_replaced_before_the_write_is_taken_again() -> TestResult {
    let mut w = world().await?;
    w.turn(1, false)?;
    let id = w.made("a", "v").await?;
    assert_eq!(w.value(id, &Binding::Generic).await?, "v");
    w.turn(2, false)?;
    let (status, _, body) = w.rotate(w.boss, id, json!({"value": "w"})).await?;
    assert_eq!(
        (status, &body["current_version"], &body["version"]),
        (200, &json!(2), &json!(2)),
        "{body}"
    );
    assert_eq!(w.value(id, &Binding::Generic).await?, "w");
    // The tries that wrote nothing left nothing.
    let traces = [
        "secret.create allowed",
        "secret.rotate allowed",
        "object.created 1",
        "object.altered 2",
    ];
    assert_eq!(w.traces().await?, traces);

    // One that is always replaced ends the call, and nothing is changed.
    w.turn(usize::MAX, false)?;
    let (status, _, body) = w.rotate(w.boss, id, json!({"value": "x"})).await?;
    assert_eq!(
        (status, &body["error"]["code"]),
        (500, &json!("internal")),
        "{body}"
    );
    w.turn(0, true)?;
    let (status, _, body) = w.rotate(w.boss, id, json!({"value": "x"})).await?;
    assert_eq!(
        (status, &body["error"]["class"]),
        (503, &json!("KRISHIV_SECRET_KEY_REFUSED")),
        "{body}"
    );
    assert_eq!(w.value(id, &Binding::Generic).await?, "w");
    // Each ended call left one `failed` record, and no event.
    let failed = ["secret.rotate failed"; 2];
    let [made, turned, events @ ..] = &traces;
    let mut left = vec![*made, *turned];
    left.extend(failed);
    left.extend(events);
    assert_eq!(w.traces().await?, left);
    assert_eq!(
        w.records("secret.rotate").await?[1..],
        ["internal", "KRISHIV_SECRET_KEY_REFUSED"]
            .map(|why| format!("failed {why} secret {id} main.sales.a"))
    );
    Ok(())
}

#[tokio::test]
async fn rotates_at_once_are_one_after_the_other_and_a_drop_ends_them() -> TestResult {
    let w = world().await?;
    let id = w.made("a", "v").await?;
    let (one, two) = tokio::join!(
        w.rotate(w.boss, id, json!({"value": "one"})),
        w.rotate(w.boss, id, json!({"value": "two"})),
    );
    let (one, two) = (one?, two?);
    assert_eq!((one.0, two.0), (200, 200), "{} {}", one.2, two.2);
    let version = |answer: &Answer| answer.2["current_version"].as_i64();
    let (last, mut versions) = if version(&one) > version(&two) {
        ("one", [version(&two), version(&one)])
    } else {
        ("two", [version(&one), version(&two)])
    };
    versions.sort_unstable();
    assert_eq!(versions, [Some(2), Some(3)]);
    assert_eq!(w.value(id, &Binding::Generic).await?, last);

    let path = format!("objects/{id}");
    let (dropped, turned) = tokio::join!(
        w.write(w.boss, "DELETE", &path, None, None),
        w.rotate(w.boss, id, json!({"value": "late"})),
    );
    let (dropped, turned) = (dropped?, turned?);
    assert!(
        (200..300).contains(&dropped.0),
        "{} {}",
        dropped.0,
        dropped.2
    );
    assert!([200, 404].contains(&turned.0), "{} {}", turned.0, turned.2);
    assert!(w.value(id, &Binding::Generic).await.is_err());
    assert_eq!(names(&w.ok(w.boss, "secrets").await?), [""; 0]);
    Ok(())
}

#[tokio::test]
async fn a_secret_of_another_workspace_is_absent() -> TestResult {
    let mut w = world().await?;
    let (id, home, other) = (w.made("a", "v").await?, w.ws, Uuid::new_v4());
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1::text)")
        .bind(other)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         SELECT org_id, $2, 'b', 'b', $2::text, region FROM workspaces WHERE id = $1",
    )
    .bind(home)
    .bind(other)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = w.db.store.workspace(w.org, other).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
    )
    .bind(w.org)
    .bind(other)
    .bind(w.boss)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    w.ws = other;
    // The caller may use the other workspace: what follows is absent, not refused.
    assert_eq!(names(&w.ok(w.boss, "secrets").await?), [""; 0]);
    let (status, ..) = w.rotate(w.boss, id, json!({"value": "w"})).await?;
    assert_eq!(status, 404);
    let path = format!("secrets/{id}");
    let body = json!({"comment": "x"});
    let (status, ..) = w
        .write(w.boss, "PATCH", &path, Some("\"1\""), Some(&body))
        .await?;
    assert_eq!(status, 404);
    // Nor does a schema of the other workspace take one.
    let (status, ..) = w.make(w.boss, "b", "v").await?;
    assert_eq!(status, 404);
    w.ws = home;
    assert_eq!(w.value(id, &Binding::Generic).await?, "v");
    Ok(())
}

#[tokio::test]
async fn a_secret_is_made_only_with_use_on_its_schema() -> TestResult {
    let w = world().await?;
    // A viewer uses the catalogs and no schema; a `USE` grant on the catalog would reach its schemas too.
    w.viewer(w.reader).await?;
    w.grant_create(w.reader, "secret", "schema", w.schema)
        .await?;
    let (status, _, body) = w.make(w.reader, "a", "v").await?;
    assert_eq!(status, 403, "{body}");
    assert_eq!(w.traces().await?, ["secret.create denied"]);
    assert_eq!(names(&w.ok(w.boss, "secrets").await?), [""; 0]);

    w.grant(w.reader, "USE", "schema", w.schema).await?;
    let (status, _, body) = w.make(w.reader, "a", "v").await?;
    assert_eq!(status, 201, "{body}");
    Ok(())
}

/// One record for each refusal, also of what the caller does not see; none for what is not there.
#[tokio::test]
async fn a_refusal_leaves_one_record_and_an_absent_secret_none() -> TestResult {
    let w = world().await?;
    let id = w.made("a", "v").await?;
    let view = w.object(w.schema, "view", "relation", "v").await?;
    let change = async |id: Uuid, status: u16| -> Result<[Value; 2], Box<dyn Error>> {
        let turned = w.rotate(w.reader, id, json!({"value": "w"})).await?;
        let body = json!({"comment": "x"});
        let path = format!("secrets/{id}");
        let patched = w
            .write(w.reader, "PATCH", &path, Some("\"1\""), Some(&body))
            .await?;
        assert_eq!((turned.0, patched.0), (status, status), "{}", turned.2);
        Ok([turned, patched].map(|answer| answer.2["error"]["message"].clone()))
    };
    let absent = change(Uuid::new_v4(), 404).await?;
    let body = json!({"schema_id": Uuid::new_v4(), "name": "b", "kind": "generic", "value": "v"});
    let (status, ..) = w
        .write(w.reader, "POST", "secrets", None, Some(&body))
        .await?;
    assert_eq!(status, 404);
    // A view is no secret, seen or not.
    assert_eq!(change(view, 404).await?, absent);
    assert_eq!(
        w.traces().await?,
        ["secret.create allowed", "object.created 1"]
    );

    assert_eq!(change(id, 404).await?, absent);
    let (status, ..) = w.make(w.reader, "b", "v").await?;
    assert_eq!(status, 404);
    let hidden = [
        "secret.create allowed",
        "secret.create denied",
        "secret.rotate denied",
        "secret.update denied",
        "object.created 1",
    ];
    assert_eq!(w.traces().await?, hidden);
    for action in ["secret.rotate", "secret.update"] {
        let records = w.records(action).await?;
        assert!(
            records[0].contains(&format!("secret {id}")),
            "{action}: {records:?}"
        );
    }
    let made = w.records("secret.create").await?;
    assert!(
        made[1].contains(&format!("schema {}", w.schema)),
        "{made:?}"
    );

    // Seen, but not the caller's to change: the handler records it, and the access check no second time.
    w.enter().await?;
    w.grant(w.reader, "READ", "secret", id).await?;
    change(id, 403).await?;
    let (status, ..) = w.make(w.reader, "b", "v").await?;
    assert_eq!(status, 403);
    for action in ["secret.create", "secret.rotate", "secret.update"] {
        let records = w.records(action).await?;
        let denied = records.iter().filter(|r| r.starts_with("denied")).count();
        // One while the secret was hidden, one now.
        assert_eq!(denied, 2, "{action}: {records:?}");
    }
    Ok(())
}

#[tokio::test]
async fn an_allowed_write_that_fails_leaves_a_failed_record_without_the_value() -> TestResult {
    let w = world().await?;
    let id = w.made("a", "v").await?;
    let (status, ..) = w.make(w.boss, "A", "hunter2").await?;
    assert_eq!(status, 409);
    let body = json!({"value": "hunter2", "host": "h.example"});
    let (status, ..) = w.rotate(w.boss, id, body).await?;
    assert_eq!(status, 400);
    let (status, ..) = w
        .write(
            w.boss,
            "PATCH",
            &format!("secrets/{id}"),
            Some("\"7\""),
            Some(&json!({"comment": "x"})),
        )
        .await?;
    assert_eq!(status, 412);
    assert_eq!(
        w.records("secret.create").await?,
        [
            format!("allowed - secret {id} main.sales.a"),
            "failed conflict secret - main.sales.A".to_owned(),
        ]
    );
    assert_eq!(
        w.records("secret.rotate").await?,
        [format!("failed invalid_request secret {id} main.sales.a")]
    );
    assert_eq!(
        w.records("secret.update").await?,
        [format!("failed conflict secret {id} main.sales.a")]
    );
    assert!(!w.trail().await?.contains("hunter2"));
    assert_eq!(w.value(id, &Binding::Generic).await?, "v");
    Ok(())
}

#[tokio::test]
async fn a_body_without_names_is_refused_and_not_repeated() -> TestResult {
    let w = world().await?;
    let id = w.made("a", "v").await?;
    let rotate = format!("secrets/{id}:rotate");
    for body in [
        json!(["hunter2"]),
        json!("hunter2"),
        json!(90210777),
        json!(-90210777),
        json!(9021.0777),
        json!(true),
        json!(null),
        json!([w.schema, "b", "generic", null, "hunter2", null]),
    ] {
        for path in [rotate.as_str(), "secrets"] {
            let (status, _, said) = w.write(w.boss, "POST", path, None, Some(&body)).await?;
            assert_eq!(status, 400, "{path} {body}: {said}");
            let said = said.to_string();
            for value in ["hunter2", "90210777", "9021.0777"] {
                assert!(!said.contains(value), "{path} {body}: {said}");
            }
        }
    }
    assert_eq!(w.value(id, &Binding::Generic).await?, "v");
    assert_eq!(names(&w.ok(w.boss, "secrets").await?), ["a"]);
    Ok(())
}

/// More hidden secrets come first than one page reads rows: the page goes on to the one the caller sees.
#[tokio::test]
async fn a_secret_behind_many_hidden_ones_is_listed() -> TestResult {
    let w = world().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "WITH made AS ( \
             INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             SELECT $1, $2, gen_random_uuid(), $3, 'secret', 'secret', 'h' || n, 'h' || n, $4, $4 \
             FROM generate_series(1, 10500) n RETURNING id) \
         INSERT INTO secrets (org_id, workspace_id, object_id, secret_kind, current_version, created_by) \
         SELECT $1, $2, id, 'generic', 1, $4 FROM made",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.schema)
    .bind(w.boss)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    w.enter().await?;
    let page = w.ok(w.reader, "secrets").await?;
    assert_eq!(
        (names(&page), page["next_page_token"].as_str()),
        (vec![], None)
    );

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let last: Uuid = sqlx::query_scalar("SELECT id FROM objects WHERE name = 'h9999'")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    w.grant(w.reader, "READ", "secret", last).await?;
    assert_eq!(names(&w.ok(w.reader, "secrets").await?), ["h9999"]);
    Ok(())
}

#[tokio::test]
async fn a_refusal_in_the_system_catalog_is_recorded_once() -> TestResult {
    let w = world().await?;
    let id = w.made("a", "v").await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "UPDATE catalogs SET kind = 'system', role = 'system', location_id = NULL WHERE id = $1",
    )
    .bind(w.catalog)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (made, _, body) = w.make(w.boss, "b", "v").await?;
    let (turned, ..) = w.rotate(w.boss, id, json!({"value": "w"})).await?;
    assert_eq!((made, turned), (403, 403), "{body}");
    assert_eq!(
        w.traces().await?,
        [
            "secret.create allowed",
            "secret.create denied",
            "secret.rotate denied",
            "object.created 1"
        ]
    );
    Ok(())
}
