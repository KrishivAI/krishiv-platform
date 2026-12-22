// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What every journey step shares: the unwritten step, and an organization served by `platformd serve` on its own
//! migrated database (needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`).

use std::error::Error;
use std::net::SocketAddr;
use std::time::Duration;

use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId as _, WorkspaceId};
use platformd::serve::{ServeConfig, ServeError, start};
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// The result of a journey test.
pub(crate) type Step = Result<(), Box<dyn Error>>;

/// Where the served console is, by its configuration.
pub(crate) const CONSOLE_URL: &str = "https://console.krishiv.test";

/// A step whose body is not written: it fails, naming the PR that brings what it needs. Every caller is `#[ignore]`d with
/// the same PR, so the run lists the skeleton and the gate does not fail on it.
pub(crate) fn pending(pr: &str, what: &str) -> Step {
    Err(format!("not built yet ({pr}): {what}").into())
}

/// The organization Acme after setup, served: Asha, who set it up, and its default workspace with the empty schema
/// `main.sales`.
pub(crate) struct Acme {
    pub(crate) db: TestDb,
    pub(crate) org: Uuid,
    pub(crate) asha: Uuid,
    pub(crate) ws: WorkspaceId,
    pub(crate) catalog: Uuid,
    schema: Uuid,
    public: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), ServeError>>,
}

impl Acme {
    pub(crate) async fn new() -> Result<Self, Box<dyn Error>> {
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
        let ws = made
            .workspace_id
            .ok_or("setup makes the default workspace")?;
        made.tx.commit().await?;

        let (catalog, schema) = (Uuid::now_v7(), Uuid::now_v7());
        let mut tx = db.store.workspace(org, ws).await?;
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

        let started = start(&config(&db)?).await?;
        let public = started.public_addr()?;
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(started.run(async move {
            let _ = stopped.await;
        }));
        Ok(Self {
            db,
            org,
            asha,
            ws: WorkspaceId::from_uuid(ws),
            catalog,
            schema,
            public,
            stop,
            task,
        })
    }

    /// Stops the server; a step ends with it, so that a failed run fails the step.
    pub(crate) async fn stop(self) -> Step {
        let _ = self.stop.send(());
        tokio::time::timeout(Duration::from_secs(30), self.task).await???;
        Ok(())
    }

    /// An active person who is a member of the workspace and holds no role or grant in it.
    pub(crate) async fn person(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let key = name.to_lowercase();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, 'person', $3, $4, $5, $5, 'active')",
        )
        .bind(self.org)
        .bind(id)
        .bind(name)
        .bind(&key)
        .bind(format!("{key}@example.com"))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = self.db.store.workspace(self.org, self.ws.as_uuid()).await?;
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
        )
        .bind(self.org)
        .bind(self.ws.as_uuid())
        .bind(id)
        .bind(self.asha)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A table `main.sales.<name>` of Asha's: its id.
    pub(crate) async fn table(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let mut tx = self.db.store.workspace(self.org, self.ws.as_uuid()).await?;
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, $3, $4, 'table', 'relation', $5, $5, $6, $6)",
        )
        .bind(self.org)
        .bind(self.ws.as_uuid())
        .bind(id)
        .bind(self.schema)
        .bind(name)
        .bind(self.asha)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ($1, $2, $3, 'iceberg', $4, true, $5)",
        )
        .bind(self.org)
        .bind(self.ws.as_uuid())
        .bind(id)
        .bind(format!("s3://b/{name}"))
        .bind(self.asha)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A new personal `write` token of `person`.
    pub(crate) async fn token(&self, person: Uuid) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let created = token::create(
            &mut tx,
            self.org,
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
    pub(crate) async fn call(
        &self,
        token: &str,
        method: &str,
        path: &str,
        body: &str,
    ) -> Result<(u16, Value), Box<dyn Error>> {
        let mut stream = TcpStream::connect(self.public).await?;
        let request = format!(
            "{method} /api/v1/w/{}{path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n\r\n{body}",
            self.ws,
            body.len()
        );
        stream.write_all(request.as_bytes()).await?;
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(30), stream.read_to_string(&mut answer)).await??;
        let (head, body) = answer.split_once("\r\n\r\n").ok_or("no head")?;
        let status = head.split(' ').nth(1).ok_or("no status line")?.parse()?;
        let body = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body).map_err(|e| format!("{method} {path}: {e}: {answer}"))?
        };
        Ok((status, body))
    }
}

/// Serve's configuration on loopback ports, with nothing optional on.
fn config(db: &TestDb) -> Result<ServeConfig, Box<dyn Error>> {
    let any: SocketAddr = "127.0.0.1:0".parse()?;
    Ok(ServeConfig {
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
        authority_dir: None,
        computes: None,
        storage_root: None,
        samples_dir: None,
        admission: Admission::default(),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
    })
}
