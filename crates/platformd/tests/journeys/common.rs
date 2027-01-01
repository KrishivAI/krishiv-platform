// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What every journey step shares: an install with an admin, a running `serve`, and requests to it.

use std::collections::BTreeMap;
use std::error::Error;
use std::net::SocketAddr;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, Method, Request, StatusCode, header};
use hyper_util::rt::TokioIo;
use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_catalog::iceberg::store::{
    SchemaRow, Writer, create_managed_catalog, create_schema,
};
use krishiv_platform_catalog::volumes::create::create_workspace_volumes;
use krishiv_platform_catalog::volumes::hidden::WORKSPACE_SCHEMA;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::backend::EngineArtifact;
use krishiv_platform_computes::local::LocalConfig;
use krishiv_platform_identity::authority::ListenerNames;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId as _, VolumeId, WorkspaceId};
use platformd::compute_loop::{Computes, LocalComputes};
use platformd::compute_specs::MemberEngine;
use platformd::managed::StorageRoot;
use platformd::object_store::ObjectStoreConfig;
use platformd::programs_tls::ProgramsTlsConfig;
use platformd::serve::{ServeConfig, ServeError, start};
use platformd::settings_file::{ComputeSettings, JobSettings, MailSettings};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// The console's address in an install without an object store.
pub(crate) const CONSOLE_URL: &str = "https://console.krishiv.test";

/// The result of a journey test.
pub(crate) type Step = Result<(), Box<dyn Error>>;

/// A step whose body is not written: it fails, naming the PR that brings what it needs. Every caller is `#[ignore]`d with
/// the same PR, so the run lists the skeleton and the gate does not fail on it.
pub(crate) fn pending(pr: &str, what: &str) -> Step {
    Err(format!("not built yet ({pr}): {what}").into())
}

/// One answer of the API.
pub(crate) struct Answer {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Value,
}

impl Answer {
    /// The body, when the status is the expected one.
    pub(crate) fn expect(self, status: StatusCode) -> Result<Value, Box<dyn Error>> {
        if self.status != status {
            return Err(format!("expected {status}, got {}: {}", self.status, self.body).into());
        }
        Ok(self.body)
    }
}

/// The folder of an install that runs computes. Its members outlive a stopped `serve`, so they are stopped when it is
/// dropped.
struct ComputeFiles(PathBuf);

impl ComputeFiles {
    fn new() -> std::io::Result<Self> {
        let base = std::env::temp_dir().join(format!("platformd-journey-{}", Uuid::new_v4()));
        std::fs::create_dir(&base)?;
        Ok(Self(base))
    }

    /// The process ids of the members whose end is not recorded.
    fn members(&self) -> Vec<i32> {
        let Ok(folders) = std::fs::read_dir(self.0.join("computes")) else {
            return Vec::new();
        };
        folders
            .filter_map(|folder| {
                let state = std::fs::read(folder.ok()?.path().join("state.json")).ok()?;
                let state: Value = serde_json::from_slice(&state).ok()?;
                if !state["finished_at"].is_null() {
                    return None;
                }
                i32::try_from(state["pid"].as_i64()?).ok()
            })
            .filter(|pid| *pid > 1)
            .collect()
    }
}

impl Drop for ComputeFiles {
    fn drop(&mut self) {
        // The id of a member that ended unrecorded can be another process's by now.
        let mut members = self.members();
        members.retain(|pid| runs(*pid));
        for pid in &members {
            signal("-TERM", *pid);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        for pid in members {
            while runs(pid) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            if runs(pid) {
                signal("-KILL", pid);
            }
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Sends `name` to the process group of the member `pid`, which leads it.
fn signal(name: &str, pid: i32) {
    let _ = std::process::Command::new("kill")
        .args([name, "--", &format!("-{pid}")])
        .status();
}

/// Whether the process `pid` runs: a member that ended stays as a zombie of this process until it is reaped.
fn runs(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        // The state follows the command's name, which is in parentheses and can hold any character.
        stat.rsplit_once(") ")
            .is_some_and(|(_, rest)| !rest.starts_with(['Z', 'X']))
    })
}

/// The running `serve` of an install, and the folder of its computes.
struct Serving {
    /// `serve` stops when this is sent to or dropped.
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<(), ServeError>>,
    computes: Option<ComputeFiles>,
}

impl Drop for Serving {
    /// Also when a step fails, `serve` ends before its members are stopped: until then it can start another.
    fn drop(&mut self) {
        drop(self.stop.take());
        if self.computes.is_some() && !self.task.is_finished() {
            let ended = tokio::task::block_in_place(|| {
                Handle::current().block_on(async {
                    tokio::time::timeout(Duration::from_secs(30), &mut self.task).await
                })
            });
            if ended.is_err() {
                eprintln!("serve did not stop in 30 s: a member it starts now is left running");
            }
        }
    }
}

/// Members of the engine binary `engine`, as processes of this machine under `base`.
fn local_computes(
    engine: &str,
    base: &Path,
    ports: RangeInclusive<u16>,
) -> Result<Computes, Box<dyn Error>> {
    Ok(Computes::Local(LocalComputes {
        engine: MemberEngine {
            artifact: EngineArtifact::Binary(engine.into()),
            version: "0.3.1".into(),
            member_id: false,
            catalogs: false,
            access_check: false,
            statements: false,
            pipelines: false,
            metric_views: false,
        },
        local: LocalConfig {
            root: base.join("computes"),
            ports,
            host: "127.0.0.1".parse()?,
            advertised_host: Some("localhost".into()),
            cgroup: None,
            local_users: None,
            log_writer: None,
        },
    }))
}

/// An install with one organization, one workspace and its admin, and a running `serve`.
pub(crate) struct Install {
    pub(crate) db: TestDb,
    pub(crate) org: Uuid,
    pub(crate) workspace: Uuid,
    /// The admin.
    pub(crate) person: Uuid,
    /// The console's address: the `Origin` of the console session's requests.
    origin: &'static str,
    /// The admin's console session cookie, `name=value`.
    session: String,
    /// The admin's token.
    pub(crate) admin: String,
    /// The workspace's public id.
    pub(crate) ws: String,
    public: SocketAddr,
    serving: Serving,
}

impl Install {
    /// Sets up the install and starts `serve` on a free port.
    pub(crate) async fn start() -> Result<Self, Box<dyn Error>> {
        Self::start_with(None).await
    }

    /// [`Install::start`] with computes: members of the engine binary that `KRISHIV_PLATFORM_TEST_ENGINE` names, on
    /// `ports`. Tests run beside each other, so each caller has its own ports.
    pub(crate) async fn start_with_engine(
        ports: RangeInclusive<u16>,
    ) -> Result<Self, Box<dyn Error>> {
        let engine = std::env::var("KRISHIV_PLATFORM_TEST_ENGINE")
            .map_err(|e| format!("KRISHIV_PLATFORM_TEST_ENGINE: {e}"))?;
        Self::configured(None, Some((engine, ports)), ComputeSettings::default()).await
    }

    /// [`Install::start_with_engine`] with an engine binary that is not there: the scheduler starts runs, and no compute
    /// of theirs starts.
    pub(crate) async fn start_without_engine(
        ports: RangeInclusive<u16>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::configured(
            None,
            Some(("/nonexistent/krishiv".to_owned(), ports)),
            ComputeSettings::default(),
        )
        .await
    }

    /// [`Install::start`] with an object store. The test's store is on loopback, which serves a console opened on this
    /// machine only.
    pub(crate) async fn start_with(
        object_store: Option<ObjectStoreConfig>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::configured(object_store, None, ComputeSettings::default()).await
    }

    /// [`Install::start`] with this `[compute]` section.
    pub(crate) async fn start_priced(compute: ComputeSettings) -> Result<Self, Box<dyn Error>> {
        Self::configured(None, None, compute).await
    }

    async fn configured(
        object_store: Option<ObjectStoreConfig>,
        engine: Option<(String, RangeInclusive<u16>)>,
        compute: ComputeSettings,
    ) -> Result<Self, Box<dyn Error>> {
        let origin = if object_store.is_some() {
            "http://localhost:8470"
        } else {
            CONSOLE_URL
        };
        let db = TestDb::new().await?;
        let mut tx = db.store.cross_organization().await?;
        let identity = init_identity(&mut tx, Uuid::new_v4(), None, None).await?;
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
        let (org, person) = (made.org_id, made.principal_id);
        let ws = made.workspace_id.ok_or("setup makes a workspace")?;
        made.tx.commit().await?;

        let mut tx = db.store.organization(org).await?;
        let created = token::create(
            &mut tx,
            org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: person,
                name: "journey",
                scope: TokenScope::Write,
                expiry: Expiry::Longest,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        tx.commit().await?;

        let (files, computes) = match engine {
            Some((binary, ports)) => {
                let files = ComputeFiles::new()?;
                let computes = local_computes(&binary, &files.0, ports)?;
                (Some(files), Some(computes))
            }
            None => (None, None),
        };
        // The runs' logs lie in it.
        let storage_root = files
            .as_ref()
            .map(|files| StorageRoot::parse(&format!("file://{}/volumes", files.0.display())))
            .transpose()?;
        let any: SocketAddr = "127.0.0.1:0".parse()?;
        // The MCP endpoint is served only with the listener a compute's programs use.
        let programs_tls = files
            .as_ref()
            .map(|files| {
                ListenerNames::parse("platformd-programs").map(|names| ProgramsTlsConfig {
                    addr: any,
                    names,
                    root_file: Some(files.0.join("root.pem")),
                })
            })
            .transpose()?;
        let started = start(&ServeConfig {
            app: db.options(Role::App),
            cross_org: db.options(Role::CrossOrg),
            position: db.options(Role::Position),
            housekeeping: db.options(Role::Housekeeping),
            public: any,
            ops: any,
            object_store,
            console_dir: None,
            forwarded: None,
            console_url: origin.to_owned(),
            programs_socket: None,
            mcp_spool_dir: None,
            compute_internal: None,
            programs_tls,
            router: None,
            external_uid: None,
            sandboxes: None,
            authority_dir: files.as_ref().map(|files| files.0.join("authority")),
            root_key: None,
            computes,
            storage_root,
            samples_dir: None,
            admission: Admission::default(),
            backup: platformd::backup::targets::BackupSettings::default(),
            limits: RequestLimits::default(),
            jobs: JobSettings::default(),
            mail: MailSettings::default(),
            compute,
            egress: Egress::default(),
            oidc_secrets: EnvOrFile::env_only(),
        })
        .await?;
        let public = started.public_addr()?;
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(started.run(async move {
            let _ = stopped.await;
        }));
        let mut install = Self {
            db,
            org,
            workspace: ws,
            person,
            origin,
            session: String::new(),
            admin: created.text.expose().to_owned(),
            ws: WorkspaceId::from_uuid(ws).to_string(),
            public,
            serving: Serving {
                stop: Some(stop),
                task,
                computes: files,
            },
        };
        let signed_in = install
            .send(
                Method::POST,
                "/api/v1/auth/password",
                Some(&json!({ "email": "asha@example.com", "password": "a long enough password" })),
                &[(header::ORIGIN, origin)],
            )
            .await?;
        let cookie = signed_in
            .headers
            .get(header::SET_COOKIE)
            .ok_or_else(|| format!("no session cookie: {}", signed_in.body))?
            .to_str()?;
        install.session = cookie.split(';').next().ok_or("a cookie")?.to_owned();
        // Organization writes need a second sign-in step. Enrolling one takes a browser's passkey, so the test skips
        // it: its own session is marked as fully signed in.
        sqlx::query("UPDATE sessions SET stage = 'full'")
            .execute(&mut install.db.connect_admin().await?)
            .await?;
        Ok(install)
    }

    /// Ages every kept version by two minutes, so the next save adds a version: a save by the same author within a
    /// minute of the last one replaces it.
    pub(crate) async fn age_history(&self) -> Step {
        let mut tx = self.db.store.workspace(self.org, self.workspace).await?;
        sqlx::query("UPDATE object_versions SET started_at = started_at - interval '2 minutes'")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Makes a managed volume of the admin's, as rows (no route creates one yet); answers the path of its files.
    pub(crate) async fn volume(&self) -> Result<String, Box<dyn Error>> {
        let (org, ws, person) = (self.org, self.workspace, self.person);
        let mut tx = self.db.store.workspace(org, ws).await?;
        let writer = Writer {
            org_id: org,
            workspace_id: ws,
            principal: person,
        };
        let catalog = create_managed_catalog(&mut tx, writer, "main").await?;
        let (schema, volume) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
        )
        .bind(org)
        .bind(ws)
        .bind(schema)
        .bind(catalog.id)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 'volume', 'volume', 'v', 'v', $5, $5)",
        )
        .bind(org)
        .bind(ws)
        .bind(volume)
        .bind(schema)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
             VALUES ($1, $2, $3, 'managed', $4, true, $5)",
        )
        .bind(org)
        .bind(ws)
        .bind(volume)
        .bind(format!("o/{org}/w/{ws}/v/{volume}/"))
        .bind(person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(format!(
            "/api/v1/w/{}/volumes/{}/files",
            self.ws,
            VolumeId::from_uuid(volume)
        ))
    }

    /// Makes the workspace's hidden volumes, as rows (its creation does not make them yet): its runs' logs lie in one.
    pub(crate) async fn hidden_volumes(&self) -> Step {
        let writer = Writer {
            org_id: self.org,
            workspace_id: self.workspace,
            principal: self.person,
        };
        let mut tx = self.db.store.workspace(self.org, self.workspace).await?;
        let main = create_managed_catalog(&mut tx, writer, "main").await?;
        let shown = create_schema(&mut tx, writer, &main, "raw", BTreeMap::new()).await?;
        let catalog_id: Uuid = sqlx::query_scalar(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), 'system', 'system', 'system', 'system', $3, $3) RETURNING id",
        )
        .bind(self.org)
        .bind(self.workspace)
        .bind(self.person)
        .fetch_one(&mut *tx)
        .await?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $4, $5, $5) RETURNING id",
        )
        .bind(self.org)
        .bind(self.workspace)
        .bind(catalog_id)
        .bind(WORKSPACE_SCHEMA)
        .bind(self.person)
        .fetch_one(&mut *tx)
        .await?;
        let hidden = SchemaRow {
            id,
            catalog_id,
            name: WORKSPACE_SCHEMA.to_owned(),
            name_key: WORKSPACE_SCHEMA.to_owned(),
            ..shown
        };
        create_workspace_volumes(&mut tx, writer, &hidden).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Stops `serve`.
    pub(crate) async fn stop(mut self) -> Step {
        drop(self.serving.stop.take());
        tokio::time::timeout(Duration::from_secs(30), &mut self.serving.task).await???;
        Ok(())
    }

    /// One request with a bearer token; `if_match` is sent when given.
    pub(crate) async fn call(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<&Value>,
        if_match: Option<&str>,
    ) -> Result<Answer, Box<dyn Error>> {
        let bearer = format!("Bearer {token}");
        let mut with = vec![(header::AUTHORIZATION, bearer.as_str())];
        if let Some(tag) = if_match {
            with.push((header::IF_MATCH, tag));
        }
        self.send(method, path, body, &with).await
    }

    /// One request from the admin's console session: some routes refuse a token.
    pub(crate) async fn console(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        if_match: Option<&str>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut with = vec![
            (header::COOKIE, self.session.as_str()),
            (header::ORIGIN, self.origin),
            (HeaderName::from_static("x-krishiv-csrf"), "1"),
        ];
        if let Some(tag) = if_match {
            with.push((header::IF_MATCH, tag));
        }
        self.send(method, path, body, &with).await
    }

    /// A `PUT` of bytes, such as a project's bundle, with a bearer token.
    pub(crate) async fn put_bytes(
        &self,
        token: &str,
        path: &str,
        content_type: &str,
        body: &[u8],
    ) -> Result<Answer, Box<dyn Error>> {
        let bearer = format!("Bearer {token}");
        let with = [(header::AUTHORIZATION, bearer.as_str())];
        self.exchange(Method::PUT, path, content_type, body.to_vec().into(), &with)
            .await
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        with: &[(HeaderName, &str)],
    ) -> Result<Answer, Box<dyn Error>> {
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        self.exchange(method, path, "application/json", body, with)
            .await
    }

    /// A request with `with` as further headers; a `Host` among them takes the place of `localhost`.
    pub(crate) async fn exchange(
        &self,
        method: Method,
        path: &str,
        content_type: &str,
        body: Body,
        with: &[(HeaderName, &str)],
    ) -> Result<Answer, Box<dyn Error>> {
        let host = with
            .iter()
            .find(|(name, _)| *name == header::HOST)
            .map_or("localhost", |(_, value)| *value);
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, content_type)
            .header("Idempotency-Key", Uuid::new_v4().to_string());
        for (name, value) in with.iter().filter(|(name, _)| *name != header::HOST) {
            request = request.header(name, *value);
        }
        let request = request.body(body)?;
        let stream = TcpStream::connect(self.public).await?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        let connection = tokio::spawn(connection);
        let answer = sender.send_request(request).await?;
        let status = answer.status();
        let headers = answer.headers().clone();
        let bytes = axum::body::to_bytes(Body::new(answer.into_body()), 1 << 20).await?;
        connection.abort();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            // A refusal of the MCP endpoint is plain text.
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        Ok(Answer {
            status,
            headers,
            body,
        })
    }

    /// A request as the admin, without `If-Match`.
    pub(crate) async fn admin(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        self.call(&self.admin, method, path, body, None).await
    }

    /// A new service principal with a token and no grant or role; answers its id and the token.
    pub(crate) async fn service_principal(
        &self,
        name: &str,
    ) -> Result<(String, String), Box<dyn Error>> {
        let made = self
            .console(
                Method::POST,
                "/api/v1/org/service-principals",
                Some(&json!({ "name": name })),
                None,
            )
            .await?
            .expect(StatusCode::CREATED)?;
        let id = made["id"].as_str().ok_or("a principal id")?.to_owned();
        let token = self
            .console(
                Method::POST,
                &format!("/api/v1/org/service-principals/{id}/tokens"),
                Some(&json!({ "name": "journey", "scope": "write" })),
                None,
            )
            .await?
            .expect(StatusCode::CREATED)?;
        let text = token["secret"].as_str().ok_or("a token text")?.to_owned();
        Ok((id, text))
    }

    /// A service principal that is a member of the workspace with the role `operator`: it makes jobs and runs them.
    /// Answers its id and a token.
    pub(crate) async fn operator(&self, name: &str) -> Result<(String, String), Box<dyn Error>> {
        let (id, token) = self.service_principal(name).await?;
        self.console(
            Method::POST,
            &format!("/api/v1/w/{}/members", self.ws),
            Some(&json!({ "principal": id })),
            None,
        )
        .await?
        .expect(StatusCode::CREATED)?;
        self.console(
            Method::PUT,
            &format!("/api/v1/w/{}/role-bindings/{id}", self.ws),
            Some(&json!({ "roles": ["operator"] })),
            None,
        )
        .await?
        .expect(StatusCode::OK)?;
        Ok((id, token))
    }
}
