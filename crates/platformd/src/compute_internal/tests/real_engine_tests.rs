// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J6-E5 end to end against a real `krishiv server`: a member started with the settings
//! [`catalog_settings`] gives it reads `samples.tpch` through the compute-internal listener, as the statement's
//! owner, from the workspace's managed folder, in a session that only reads (the same files by their path are
//! refused). The sample is installed into that folder from a TPC-H bundle;
//! the member's token file holds a compute-internal token minted by the platform's `Signer`, and the listener
//! checks it with the production verifier (`PlatformKeys` holding that signer's key), so the whole J6-E4 chain
//! runs. Ignored by default; nightly's `real-engine` job runs it. By hand, run it with the engine `engine-version.toml`
//! pins (0.3.2, the released binary, or a build with `--features server,catalog-iceberg-rest`), a database as the other
//! `platformd` tests take one, and `tpchgen-cli` on the path:
//!
//! ```text
//! KRISHIV_PLATFORM_TEST_ENGINE=<krishiv binary> \
//!     cargo nextest run -p platformd --run-ignored only -E 'test(real_engine_tests)'
//! ```
//!
//! The engine's ports are picked by binding and dropping `127.0.0.1:0`; another process can take one in between.
//! Nightly runs these tests one at a time, which keeps that rare; the engine cannot pick its own ports yet.

use std::error::Error;
use std::io::Write as _;
use std::net::{SocketAddr, TcpListener};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use axum::extract::{Request, State};
use axum::http::uri::PathAndQuery;
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use krishiv_platform_api::Caller;
use krishiv_platform_api::FrameConfig;
use krishiv_platform_catalog::iceberg::address::Prefix;
use krishiv_platform_catalog::samples::bundle::DirBundle;
use krishiv_platform_catalog::samples::install::install;
use krishiv_platform_computes::catalog_settings::{CatalogAuth, CatalogInputs, catalog_settings};
use krishiv_platform_computes::statement_api::{
    ConnectEngine, EngineFailure, NOT_BY_NAME, Progress, READ_ONLY, READ_ONLY_POSITION_MESSAGE,
    StatementEngine, Submission, Submitted, Target,
};
use krishiv_platform_engine_client::client::{ACT_AS_GROUPS, ACT_AS_USER};
use krishiv_platform_engine_client::codec::ProstCodec;
use krishiv_platform_engine_client::proto::{
    ExecutePlanRequest, ExecutePlanResponse, Plan, Relation, Sql, UserContext,
};
use krishiv_platform_engine_client::{CLIENT_TYPE, SessionMode, TlsMaterial};
use krishiv_platform_identity::authority::{
    AdminTrust, Authority, CLIENT_CA_PATH, MemberTrust, ROLE_STATEMENTS, STATEMENTS_GROUP,
    WRITES_GROUP,
};
use krishiv_platform_identity::signer::Signer;
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_types::clock::SystemClock;
use tonic::client::Grpc;
use tonic::transport::{Certificate, ClientTlsConfig, Endpoint, Identity};
use tower::ServiceExt as _;
use uuid::Uuid;

use krishiv_platform_collector::buffer::{Buffer, DEFAULT_CAPACITY};
use krishiv_platform_collector::run::{Collector, DEFAULT_BATCH_LINES, Step};
use krishiv_platform_records::serve::{InProcess, IngestService};
use krishiv_platform_records::write::Member;

use crate::access_check::SessionAccess;
use crate::compute_internal::{FOREIGN_ROOT, ICEBERG_ROOT, METRIC_VIEWS_ROOT, router_over};
use crate::managed::{ManagedCommits, StorageRoot};
use crate::mounts::iceberg_state;

mod foreign_reads;
mod history;
mod job_loops;
mod load_route;
mod loads;
mod metric_views;
mod pipeline_checks;
mod task_sessions;
mod writes;

type TestResult = Result<(), Box<dyn Error>>;

const MEMBER: &str = "member-1";
const LONG: Duration = Duration::from_secs(60);
/// The engine's class of a refusal by role or by the allowed folders.
const NO_PERMISSION: &str = "KRISHIV_INSUFFICIENT_PERMISSIONS";

/// Removes the folder when the test ends.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The engine; killed when the test ends.
struct Server {
    child: Child,
    address: SocketAddr,
    log: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One organization, workspace `w`, person `asha`, compute `c1`, and asha's running statement on `member`, which may
/// write when `writes` (the listener then gives the member's catalog calls the scope `write`, else `read`).
async fn world(
    db: &krishiv_platform_testkit::TestDb,
    org: Uuid,
    ws: Uuid,
    asha: Uuid,
    member: Uuid,
    writes: bool,
) -> TestResult {
    let compute = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'a', 'a', 'a@x', 'a@x')",
    )
    .bind(org)
    .bind(asha)
    .execute(&mut *tx)
    .await?;
    let label = format!("l{}", ws.simple());
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'w', 'w', $3, 'local', 'active')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    // asha is the workspace's admin, as setup makes its first person: the sample installs as her, and the
    // gate lets a workspace admin see and change everything in it.
    for statement in [
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'admin', $3)",
    ] {
        sqlx::query(statement)
            .bind(org)
            .bind(ws)
            .bind(asha)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by, idle_timeout) \
         VALUES ($1, $2, $3, 'C1', 'c1', 'caaaaaaaaaaaaaaaaaaaaaaaab', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4, 1800)",
    )
    .bind(org)
    .bind(ws)
    .bind(compute)
    .bind(asha)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, \
         member_id, session_id, operation_id, idempotency_key, request_hash, state, writes, submitted_at, expires_at) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'console', $4, $5, gen_random_uuid(), gen_random_uuid(), \
         'k0', sha256('r'::bytea), 'running', $6, now(), now() + interval '1 hour')",
    )
    .bind(org)
    .bind(ws)
    .bind(asha)
    .bind(compute)
    .bind(member)
    .bind(writes)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// TPC-H at scale 0.01 as Parquet, laid out as [`DirBundle`] reads it (`deploy/samples/build.sh`'s layout).
fn bundle(dir: &Path) -> TestResult {
    let tables = [
        "customer", "lineitem", "nation", "orders", "part", "partsupp", "region", "supplier",
    ];
    let status = Command::new("tpchgen-cli")
        .args(["parquet", "-s", "0.01", "--output-dir"])
        .arg(dir)
        .stdout(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(format!("tpchgen-cli: {status}").into());
    }
    for table in tables {
        std::fs::create_dir(dir.join(table))?;
        std::fs::rename(
            dir.join(format!("{table}.parquet")),
            dir.join(table).join("part-0.parquet"),
        )?;
    }
    Ok(())
}

/// Some Parquet file under `dir`.
fn parquet_under(dir: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let mut folders = vec![dir.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder)? {
            let path = entry?.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|e| e == "parquet") {
                return Ok(path);
            }
        }
    }
    Err("no Parquet file was installed".into())
}

/// The bodies of the refusals the listener answered, in order.
type Refusals = Arc<Mutex<Vec<String>>>;

/// Keeps the answer's body in `refusals` when its status is an error's. A table's commit that meets a set
/// [`writes::Hold`] waits there first.
async fn record(
    State((refusals, knobs)): State<(Refusals, writes::Knobs)>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if let Some(hold) = knobs.taken(&request) {
        hold.wait().await;
    }
    let outage = knobs.outage(&request);
    if outage == Some(writes::Outage::Down) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let answer = next.run(request).await;
    if outage == Some(writes::Outage::AfterACommit) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if !answer.status().is_client_error() && !answer.status().is_server_error() {
        return Ok(answer);
    }
    let (parts, body) = answer.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    refusals
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(String::from_utf8_lossy(&body).into_owned());
    Ok(Response::from_parts(parts, body.into()))
}

/// The compute-internal listener over `router`, on a loopback port, its refusals kept in `refusals`.
async fn listen(
    router: axum::Router,
    refusals: &Refusals,
    knobs: &writes::Knobs,
) -> Result<SocketAddr, Box<dyn Error>> {
    let state = (refusals.clone(), knobs.clone());
    let router = router.layer(middleware::from_fn_with_state(state, record));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(address)
}

/// A member engine with the authority's server certificate, the member trust and the catalog `settings`, whose
/// token file holds `token`.
async fn start(
    authority: &Authority,
    dir: &Path,
    settings: Vec<(String, String)>,
    token: &str,
) -> Result<Server, Box<dyn Error>> {
    let binary = std::env::var("KRISHIV_PLATFORM_TEST_ENGINE")?;
    let now = SystemTime::now();
    let server = authority.issue_member_server(
        MEMBER,
        &krishiv_platform_identity::authority::ListenerNames::default(),
        now,
    )?;
    let MemberTrust {
        program_ca_pem,
        settings: trust,
    } = authority.member_trust(AdminTrust::Both);
    std::fs::write(dir.join("member.pem"), &server.chain_pem)?;
    let private = |name: &str, text: &str| -> std::io::Result<()> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(name))?
            .write_all(text.as_bytes())
    };
    private("member.key", &server.key_pem)?;
    private("member-token", token)?;
    std::fs::write(dir.join("client-ca.pem"), program_ca_pem)?;
    let client_ca = dir.join("client-ca.pem").display().to_string();
    let token = format!("file:{}", dir.join("member-token").display());
    let free = || TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr());
    let (connect, admin) = (free()?, free()?);
    let log = dir.join("log");
    let out = std::fs::File::create(&log)?;
    let mut command = Command::new(binary);
    command
        .arg("server")
        .args(["--host", "127.0.0.1"])
        .args(["--port", &admin.port().to_string()])
        .args(["--connect-port", &connect.port().to_string()]);
    // The event file, at the place under its folder that a local member has.
    let events = dir.join("events");
    tokio::fs::create_dir_all(&events).await?;
    let events = events.join("ev");
    command.args([
        "--conf",
        &format!("krishiv.events.file.path={}", events.display()),
    ]);
    let tls = [
        (
            "krishiv.server.tls.certFile".to_owned(),
            dir.join("member.pem").display().to_string(),
        ),
        (
            "krishiv.server.tls.keyFile".to_owned(),
            dir.join("member.key").display().to_string(),
        ),
    ];
    for (key, value) in tls.into_iter().chain(trust).chain(settings) {
        // The key of an object store is the server's own: it is given in the environment, as is the authority that a
        // test's database has.
        if key.starts_with("AWS_") || key == "SSL_CERT_FILE" {
            command.env(key, value);
            continue;
        }
        // The backend's stand-ins: the client CA file and the member's token file.
        let value = if key.ends_with(".token") {
            token.clone()
        } else {
            value.replace(CLIENT_CA_PATH, &client_ca)
        };
        command.args(["--conf", &format!("{key}={value}")]);
    }
    let child = command
        // JSON log records on stderr (an engine built with `telemetry-logs`): the catalog failure's detail.
        .env("KRISHIV_LOG", "json")
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        .spawn()?;
    let mut server = Server {
        child,
        address: connect,
        log,
    };
    for _ in 0..300 {
        if std::net::TcpStream::connect(connect).is_ok() {
            return Ok(server);
        }
        if server.child.try_wait()?.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!(
        "the server did not listen: {}",
        std::fs::read_to_string(&server.log)?
    )
    .into())
}

/// How a statement ended: run to its end, or refused by the engine before it ran (a parse or analysis
/// error, which a catalog refusing the act-as is: the table is loaded during analysis).
#[derive(Debug)]
enum Outcome {
    Ended(Progress),
    Refused(EngineFailure),
}

/// Runs `text` as `principal` on `member` and waits for its end.
async fn run(
    authority: &Authority,
    server: &Server,
    member: Uuid,
    principal: Uuid,
    text: &str,
) -> Result<Outcome, Box<dyn Error>> {
    run_at(authority, server, member, principal, text, None, None).await
}

/// [`run`], with the request's `catalog` and `schema`.
async fn run_at(
    authority: &Authority,
    server: &Server,
    member: Uuid,
    principal: Uuid,
    text: &str,
    catalog: Option<&str>,
    schema: Option<&str>,
) -> Result<Outcome, Box<dyn Error>> {
    let submission = Submission {
        target: Target {
            member_id: member,
            address: server.address.to_string(),
            principal,
            session_id: Uuid::new_v4(),
            operation_id: Uuid::new_v4(),
            mode: SessionMode::Read,
            engine_handle: None,
            act_as: None,
        },
        text: text.to_owned(),
        catalog: catalog.map(str::to_owned),
        schema: schema.map(str::to_owned),
        parameters: Default::default(),
        trace: None,
    };
    submit(authority, server, &submission).await
}

/// Runs `submission` through the statement path's engine and waits for its end.
async fn submit(
    authority: &Authority,
    server: &Server,
    submission: &Submission,
) -> Result<Outcome, Box<dyn Error>> {
    let program = authority.issue_program(ROLE_STATEMENTS, SystemTime::now())?;
    let tls = TlsMaterial {
        ca_pem: authority.root_pem().to_owned(),
        cert_pem: program.chain_pem.clone(),
        key_pem: program.key_pem.clone(),
        domain: MEMBER.to_owned(),
    };
    let engine = ConnectEngine::new(Arc::new(move |_| Ok(tls.clone())), Duration::from_secs(1));
    match engine.submit(submission).await? {
        Submitted::Accepted { .. } => Ok(Outcome::Ended(
            engine.progress(&submission.target, LONG).await?,
        )),
        Submitted::Refused(failure) => Ok(Outcome::Refused(failure)),
        other => Err(format!(
            "unexpected submit answer: {other:?}\n{}",
            std::fs::read_to_string(&server.log).unwrap_or_default()
        )
        .into()),
    }
}

/// A workspace with its storage, the compute-internal listener and a started member engine.
struct Lab {
    org: Uuid,
    ws: Uuid,
    asha: Uuid,
    member: Uuid,
    /// The managed root's folder.
    lake: PathBuf,
    /// The listener's routes, called here without the network.
    router: axum::Router,
    token: String,
    /// The prefix of the first of the catalogs asked for.
    prefix: String,
    refusals: Refusals,
    knobs: writes::Knobs,
    authority: Authority,
    server: Server,
    /// The catalog settings the member was started with.
    settings: Vec<(String, String)>,
    /// What the listener has for the foreign catalog `crm`, when the lab has it.
    foreign: Option<foreign_reads::Foreign>,
    base: Folder,
    db: krishiv_platform_testkit::TestDb,
}

impl Lab {
    /// With the managed catalogs `catalogs`, and the sample installed as asha when `samples`.
    async fn new(catalogs: &[&str], samples: bool) -> Result<Self, Box<dyn Error>> {
        Self::started(catalogs, samples, false).await
    }

    /// [`Self::new`], its member told where metric views are when `metric_views`: an engine before 0.4.0 does not
    /// start with that setting.
    async fn started(
        catalogs: &[&str],
        samples: bool,
        metric_views: bool,
    ) -> Result<Self, Box<dyn Error>> {
        Self::assembled(catalogs, samples, metric_views, false).await
    }

    /// [`Self::started`], its member told of the foreign catalog `crm` when `foreign`: that needs an engine of 0.4.0
    /// too. The catalog's rows are the test's to make.
    async fn assembled(
        catalogs: &[&str],
        samples: bool,
        metric_views: bool,
        foreign: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let db = krishiv_platform_testkit::TestDb::new().await?;
        let (org, ws, asha, member) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        // The sample is only read.
        world(&db, org, ws, asha, member, !samples).await?;
        let mut ids = Vec::new();
        let mut tx = db.store.workspace(org, ws).await?;
        for name in catalogs {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
                 VALUES ($1, $2, gen_random_uuid(), $3, lower($3), 'managed', $4, $4) RETURNING id",
            )
            .bind(org)
            .bind(ws)
            .bind(name)
            .bind(asha)
            .fetch_one(&mut *tx)
            .await?;
            ids.push(id);
        }
        tx.commit().await?;
        let base = Folder(std::env::temp_dir().join(format!("krishiv-e5-{}", Uuid::new_v4())));
        let (lake, bundle_dir, engine_dir) = (
            base.0.join("lake"),
            base.0.join("bundle"),
            base.0.join("engine"),
        );
        for dir in [&lake, &bundle_dir, &engine_dir] {
            std::fs::create_dir_all(dir)?;
        }
        // The managed root must be its owner's only (`StorageRoot::prepare`).
        std::fs::set_permissions(&lake, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;

        // The managed folder, the samples installed into it as asha, and the listener over the same state.
        let root = StorageRoot::parse(&format!("file://{}", lake.display()))?;
        root.prepare()?;
        let commits = ManagedCommits::in_folder(&root)?;
        let writes = Arc::new(commits.writes());
        let knobs = writes::Knobs::default();
        let commits = Arc::new(knobs.over(commits));
        let foreign = if foreign {
            let folder = base.0.join("root-key");
            std::fs::create_dir(&folder)?;
            std::fs::set_permissions(&folder, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
            Some(foreign_reads::Foreign::new(
                &db.store,
                commits.clone(),
                &folder,
            )?)
        } else {
            None
        };
        let state = iceberg_state(db.store.clone(), commits);
        if samples {
            bundle(&bundle_dir)?;
            let data = DirBundle::open(&bundle_dir, writes)?;
            let caller = Caller {
                org_id: org,
                principal_id: asha,
            };
            install(&state, &caller, ws, Uuid::nil(), &data, "e5", None)
                .await
                .map_err(|f| format!("install: {:?}", f.error))?;
        }
        // The member's token, minted as the compute loop mints it, and the production verifier holding the
        // signer's key (what `PlatformKeys::run` loads once the compute loop has published it).
        let keys_dir = base.0.join("keys");
        std::fs::create_dir_all(&keys_dir)?;
        std::fs::set_permissions(
            &keys_dir,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )?;
        let (signer, _) = Signer::load_or_create(&keys_dir, SystemTime::now())?;
        let token = signer.compute_internal_token(org, ws, member, SystemTime::now())?;
        let keys = PlatformKeys::new();
        let bad = keys.replace([(signer.kid().to_owned(), signer.public_key())]);
        assert!(bad.is_empty(), "the signer's key did not decode: {bad:?}");
        let refusals = Refusals::default();
        let access = SessionAccess::new(
            db.store.clone(),
            Arc::new(SystemClock),
            None,
            Arc::default(),
        );
        let ingest = IngestService::new(db.store.clone(), Arc::default());
        let router = router_over(
            state,
            access,
            &ingest,
            keys,
            FrameConfig::default(),
            None,
            foreign.as_ref().map(|foreign| foreign.reads.clone()),
        )?;
        let address = listen(router.clone(), &refusals, &knobs).await?;

        // The member's settings, as the spec resolver makes them (its managed folder made first).
        let mut folder = root
            .folder()
            .ok_or("a folder root")?
            .join("o")
            .join(org.to_string())
            .join("w")
            .join(ws.to_string());
        std::fs::create_dir_all(&folder)?;
        folder.push("");
        let names: Vec<String> = catalogs.iter().map(|&c| c.to_owned()).collect();
        let metric_views_url =
            metric_views.then(|| format!("http://{address}{METRIC_VIEWS_ROOT}/{ws}"));
        // The test's database is on a loopback address, which a member reaches only when it is named.
        let (foreign_names, networks) = if foreign.is_some() {
            (
                vec!["crm".to_owned()],
                vec!["127.0.0.1/32".to_owned(), "::1/128".to_owned()],
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let made = catalog_settings(&CatalogInputs {
            foreign_root: &format!("http://{address}{FOREIGN_ROOT}/"),
            foreign: &foreign_names,
            networks: &networks,
            iceberg_root: &format!("http://{address}{ICEBERG_ROOT}/"),
            workspace_name: "w",
            catalogs: &names,
            managed_folder: &folder,
            auth: CatalogAuth::MemberToken,
            metric_views_url: metric_views_url.as_deref(),
        })?;
        let authority = Authority::create("e5-test", SystemTime::now())?;
        // The compute's name in the engine's events, which records ingest compares. A backend sets it as
        // `<workspace id>/<compute id>`; ingest also takes the bare compute id, which the harness gives.
        let mut tx = db.store.workspace(org, ws).await?;
        let compute: Uuid =
            sqlx::query_scalar("SELECT id FROM computes WHERE org_id = $1 AND workspace_id = $2")
                .bind(org)
                .bind(ws)
                .fetch_one(&mut *tx)
                .await?;
        tx.rollback().await?;
        let mut settings = made.settings.clone();
        settings.push(("krishiv.compute.id".to_owned(), compute.to_string()));
        if foreign.is_some() {
            let authority = std::env::var("KRISHIV_PLATFORM_TEST_FOREIGN_CA")?;
            settings.push(("SSL_CERT_FILE".to_owned(), authority));
        }
        let server = start(&authority, &engine_dir, settings, &token).await?;
        Ok(Self {
            org,
            ws,
            asha,
            member,
            lake,
            router,
            token: token.to_string(),
            prefix: ids.first().map_or_else(String::new, |&catalog_id| {
                Prefix {
                    workspace_id: ws,
                    catalog_id,
                    branch_id: None,
                }
                .encode()
            }),
            refusals,
            knobs,
            authority,
            server,
            settings: made.settings,
            foreign,
            base,
            db,
        })
    }

    /// `POST`s `body` to `path` of the first catalog's Iceberg routes as asha.
    async fn post(&self, path: &str, body: &serde_json::Value) -> TestResult {
        self.ask(Method::POST, path, body.to_string()).await?;
        Ok(())
    }

    /// The answer to `method` on `path` of the first catalog's Iceberg routes as asha.
    async fn ask(
        &self,
        method: Method,
        path: &str,
        body: String,
    ) -> Result<String, Box<dyn Error>> {
        let request = Request::builder()
            .method(&method)
            .uri(format!("{ICEBERG_ROOT}/v1/{}{path}", self.prefix))
            .header("authorization", format!("Bearer {}", self.token))
            .header("x-krishiv-act-as-user", self.asha.to_string())
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body))?;
        let answer = self.router.clone().oneshot(request).await?;
        let status = answer.status();
        let text = axum::body::to_bytes(answer.into_body(), 1 << 20).await?;
        if status.is_success() {
            Ok(String::from_utf8(text.to_vec())?)
        } else {
            Err(format!(
                "{method} {path}: {status} {}",
                String::from_utf8_lossy(&text)
            )
            .into())
        }
    }

    /// Runs `text` as asha in `group`, in a plain session: not the read-only one every production call asks for.
    /// `Err` holds the engine's refusal, or the error the statement ended with.
    async fn plain(&self, group: &str, text: &str) -> Result<Result<(), String>, Box<dyn Error>> {
        let program = self
            .authority
            .issue_program(ROLE_STATEMENTS, SystemTime::now())?;
        let channel = Endpoint::from_shared(format!("https://{}", self.server.address))?
            .tls_config(
                ClientTlsConfig::new()
                    .ca_certificate(Certificate::from_pem(self.authority.root_pem()))
                    .identity(Identity::from_pem(&program.chain_pem, &*program.key_pem))
                    .domain_name(MEMBER),
            )?
            .connect()
            .await?;
        let mut grpc = Grpc::new(channel);
        grpc.ready().await?;
        let mut request = tonic::Request::new(ExecutePlanRequest {
            session_id: Uuid::new_v4().to_string(),
            user_context: Some(UserContext {
                user_id: self.asha.to_string(),
                user_name: String::new(),
            }),
            plan: Some(Plan {
                root: Some(Relation {
                    sql: Some(Sql {
                        query: text.to_owned(),
                        named_arguments: Vec::new(),
                        pos_arguments: Vec::new(),
                    }),
                    ..Relation::default()
                }),
                command: None,
            }),
            tags: Vec::new(),
            client_type: Some(CLIENT_TYPE.to_owned()),
            request_options: Vec::new(),
            operation_id: Some(Uuid::new_v4().to_string()),
            client_observed_server_side_session_id: None,
        });
        let metadata = request.metadata_mut();
        metadata.insert(ACT_AS_USER, self.asha.to_string().parse()?);
        metadata.insert(ACT_AS_GROUPS, group.parse()?);
        let answer = grpc
            .server_streaming(
                request,
                PathAndQuery::from_static("/spark.connect.SparkConnectService/ExecutePlan"),
                ProstCodec::<ExecutePlanRequest, ExecutePlanResponse>::default(),
            )
            .await;
        let mut stream = match answer {
            Ok(answer) => answer.into_inner(),
            Err(status) => return Ok(Err(status.message().to_owned())),
        };
        loop {
            match stream.message().await {
                Ok(Some(_)) => {}
                Ok(None) => return Ok(Ok(())),
                Err(status) => return Ok(Err(status.message().to_owned())),
            }
        }
    }

    /// Another person of the workspace, with no role in it and a statement open on the member.
    async fn person(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $3 || '@x', $3 || '@x')",
        )
        .bind(self.org)
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        for statement in [
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
            "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, \
             member_id, session_id, operation_id, idempotency_key, request_hash, state, writes, submitted_at, \
             expires_at) \
             SELECT org_id, workspace_id, gen_random_uuid(), $3, origin, compute_id, member_id, gen_random_uuid(), \
             gen_random_uuid(), 'k-' || $3::text, request_hash, state, writes, now(), now() + interval '1 hour' \
             FROM console_statements WHERE org_id = $1 AND workspace_id = $2 AND owner_principal = $4",
        ] {
            sqlx::query(statement)
                .bind(self.org)
                .bind(self.ws)
                .bind(id)
                .bind(self.asha)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(id)
    }

    /// Grants `verb` on the `kind` named `name`, the only one of its name here, to `grantee`, as asha. A verb for one
    /// kind of object names it after a space (`CREATE view`).
    async fn grant(&self, grantee: Uuid, verb: &str, kind: &str, name: &str) -> TestResult {
        let find = match kind {
            "catalog" => "SELECT id FROM catalogs WHERE workspace_id = $1 AND name = $2",
            "schema" => "SELECT id FROM schemas WHERE workspace_id = $1 AND name = $2",
            "table" | "metric_view" => {
                "SELECT id FROM objects WHERE workspace_id = $1 AND name = $2"
            }
            "compute" => "SELECT id FROM computes WHERE workspace_id = $1 AND name = $2",
            other => return Err(format!("no kind {other}").into()),
        };
        let (verb, of) = verb.split_once(' ').unwrap_or((verb, ""));
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let object: Uuid = sqlx::query_scalar(find)
            .bind(self.ws)
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
             granted_by) VALUES ($1, $2, gen_random_uuid(), $3, $4::text, $5, $6, $7, $8)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(kind)
        .bind(object)
        .bind(verb)
        .bind(of)
        .bind(grantee)
        .bind(self.asha)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Runs `text` as `principal` in a session that may write, through the statement path.
    async fn writing(&self, principal: Uuid, text: &str) -> Result<Outcome, Box<dyn Error>> {
        let submission = Submission {
            target: Target {
                member_id: self.member,
                address: self.server.address.to_string(),
                principal,
                session_id: Uuid::new_v4(),
                operation_id: Uuid::new_v4(),
                mode: SessionMode::Write,
                engine_handle: None,
                act_as: None,
            },
            text: text.to_owned(),
            catalog: None,
            schema: None,
            parameters: Default::default(),
            trace: None,
        };
        submit(&self.authority, &self.server, &submission).await
    }

    /// The lab's one compute.
    async fn compute(&self) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id =
            sqlx::query_scalar("SELECT id FROM computes WHERE org_id = $1 AND workspace_id = $2")
                .bind(self.org)
                .bind(self.ws)
                .fetch_one(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(id)
    }

    /// The member's event file, read to its end by its collector into records ingest.
    async fn ingest_events(&self, compute: Uuid) -> TestResult {
        let member = Member {
            org_id: self.org,
            workspace_id: self.ws,
            compute_id: compute.to_string(),
            member_id: self.member.to_string(),
        };
        let service = IngestService::new(self.db.store.clone(), Arc::default());
        let post = InProcess::new(service, member, tokio::runtime::Handle::current());
        let buffer = self.base.0.join("records.buffer");
        let prefix = self.base.0.join("engine/events/ev");
        tokio::task::spawn_blocking(move || {
            let buffer = Buffer::open(buffer, DEFAULT_CAPACITY).map_err(|e| e.to_string())?;
            let mut collector = Collector::new(prefix, buffer, post, DEFAULT_BATCH_LINES);
            for _ in 0..100 {
                let now = jiff::Timestamp::now().as_microsecond();
                match collector.finish(now).map_err(|e| e.to_string())? {
                    Step::Finished => return Ok(()),
                    Step::Retry { .. } => std::thread::sleep(Duration::from_millis(100)),
                    _ => {}
                }
            }
            Err("the event file was not read to its end".to_owned())
        })
        .await??;
        Ok(())
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.server.log).unwrap_or_default()
    }
}

/// A started member reads the installed sample through the listener as its statement's owner; another
/// principal (no open statement on the member) is refused by the listener, so the engine refuses the
/// statement in analysis with the catalog's failure.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE) and tpchgen-cli"]
async fn a_started_member_reads_the_sample_through_the_listener() -> TestResult {
    let lab = Lab::new(&[], true).await?;
    let (server, authority, refusals) = (&lab.server, &lab.authority, &lab.refusals);
    let (asha, member) = (lab.asha, lab.member);

    let end = run(
        authority,
        server,
        member,
        asha,
        "SELECT assert_true(count(*) = 25) FROM samples.tpch.nation",
    )
    .await?;
    let log = || std::fs::read_to_string(&server.log).unwrap_or_default();
    assert!(
        matches!(end, Outcome::Ended(Progress::Succeeded { .. })),
        "{end:?}\n{}",
        log()
    );
    // The rows themselves, from the managed folder's Parquet: a join of two sample tables.
    let end = run(
        authority,
        server,
        member,
        asha,
        "SELECT assert_true(count(*) = 5) FROM samples.tpch.region r \
         JOIN (SELECT DISTINCT n_regionkey FROM samples.tpch.nation) n ON r.r_regionkey = n.n_regionkey",
    )
    .await?;
    assert!(
        matches!(end, Outcome::Ended(Progress::Succeeded { .. })),
        "{end:?}\n{}",
        log()
    );
    // What a person sends to look around.
    for text in [
        "SHOW CATALOGS",
        "SHOW NAMESPACES IN samples",
        "SHOW TABLES IN samples.tpch",
        "DESCRIBE QUERY SELECT * FROM samples.tpch.nation",
        // The member's settings stay out of a statement's text.
        "SELECT assert_true('${krishiv.io.local.allowedRoots}' LIKE '%{krishiv.io%')",
        "SELECT * FROM samples.tpch.nation LIMIT 10",
        "EXPLAIN SELECT * FROM samples.tpch.nation",
    ] {
        let end = run(authority, server, member, asha, text).await?;
        assert!(
            matches!(end, Outcome::Ended(Progress::Succeeded { .. })),
            "{text}: {end:?}\n{}",
            log()
        );
    }
    // The request's `catalog` and `schema`: engine 0.3.2 refuses the `USE` they need in a session that only reads
    // (krishiv-engine #1281 allows it, after 0.3.2). When the pin moves to an engine with it, `catalog` alone
    // succeeds and `catalog` with `schema` is KRISHIV_UNSUPPORTED_FEATURE ("Leave out `schema`").
    for (catalog, schema, text) in [
        (Some("samples"), None, "SELECT count(*) FROM tpch.nation"),
        (
            Some("samples"),
            None,
            "SELECT count(*) FROM samples.tpch.nation",
        ),
        (Some("samples"), Some("tpch"), "SELECT count(*) FROM nation"),
        (None, Some("default"), "SELECT 1"),
    ] {
        let end = run_at(authority, server, member, asha, text, catalog, schema).await?;
        let Outcome::Refused(failure) = &end else {
            return Err(format!("{catalog:?} {schema:?} {text}: {end:?}").into());
        };
        assert_eq!(
            (failure.class.as_str(), failure.message.as_str()),
            (READ_ONLY, READ_ONLY_POSITION_MESSAGE),
            "{catalog:?} {schema:?} {text}: {end:?}"
        );
    }
    // The same table's files by their path, which the member itself may read, are not the person's to read.
    let file = parquet_under(&lab.lake)?;
    for path in [file.as_path(), file.parent().unwrap_or(&file)] {
        let text = format!("SELECT count(*) FROM parquet.`{}`", path.display());
        let end = run(authority, server, member, asha, &text).await?;
        let Outcome::Refused(failure) = &end else {
            return Err(format!("{text} ran: {end:?}").into());
        };
        assert_eq!(failure.class, READ_ONLY, "{text}: {end:?}");
    }
    // A principal with no open statement on the member: the listener refuses the act-as.
    let taken = || std::mem::take(&mut *refusals.lock().unwrap_or_else(PoisonError::into_inner));
    taken();
    let end = run(
        authority,
        server,
        member,
        Uuid::new_v4(),
        "SELECT count(*) FROM samples.tpch.nation",
    )
    .await?;
    let Outcome::Refused(failure) = &end else {
        return Err(format!("the stranger's statement ran: {end:?}\n{}", log()).into());
    };
    assert_eq!(failure.class, "KRISHIV_CATALOG_FAILURE", "{end:?}");
    // The listener's own answer: refused for want of an open statement, not another fault.
    let answers = taken();
    assert!(
        answers
            .iter()
            .any(|a| a.contains("runs no open statement on this member")),
        "{answers:?}\n{}",
        log()
    );
    Ok(())
}

/// What a statement that may write needs from a member, on an engine as `platformd` configures it: the engine role of
/// [`WRITES_GROUP`] and `option.write`. The group of every statement today cannot write, also in a session that is
/// not read-only. The plain sessions here are this test's own: no production call opens one. `INSERT` into a declared
/// catalog needs engine PR #1267 (0.4.0): the pinned 0.3.2 answers `KRISHIV_UNSUPPORTED_FEATURE`.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn only_the_writes_group_writes_and_only_through_the_workspace_s_catalog() -> TestResult {
    let lab = Lab::new(&["lab"], false).await?;
    lab.post("/namespaces", &serde_json::json!({"namespace": ["n"]}))
        .await?;
    lab.post(
        "/namespaces/n/tables",
        &serde_json::json!({"name": "t", "schema": {"type": "struct", "schema-id": 0, "fields": [
            {"id": 1, "name": "a", "required": false, "type": "long"},
            {"id": 2, "name": "b", "required": false, "type": "string"}]}}),
    )
    .await?;

    let insert = "INSERT INTO lab.n.t VALUES (1, 'x'), (2, 'y')";
    let refused = lab.plain(STATEMENTS_GROUP, insert).await?;
    let Err(message) = &refused else {
        return Err("the statements group wrote".into());
    };
    assert!(message.contains(NO_PERMISSION), "{message}\n{}", lab.log());
    // The statement path's own session refuses it before any role is asked.
    let end = run(&lab.authority, &lab.server, lab.member, lab.asha, insert).await?;
    let Outcome::Refused(failure) = &end else {
        return Err(format!("a read-only session wrote: {end:?}").into());
    };
    assert_eq!(failure.class, READ_ONLY, "{end:?}");

    let wrote = lab.plain(WRITES_GROUP, insert).await?;
    assert_eq!(wrote, Ok(()), "{}", lab.log());
    // Read as every statement reads: exactly the one insert's rows.
    let end = run(
        &lab.authority,
        &lab.server,
        lab.member,
        lab.asha,
        "SELECT assert_true(count(*) = 2 AND sum(a) = 3 AND max(b) = 'y') FROM lab.n.t",
    )
    .await?;
    assert!(
        matches!(end, Outcome::Ended(Progress::Succeeded { .. })),
        "{end:?}\n{}",
        lab.log()
    );

    // The engine's own catalog keeps its tables outside the workspace's folder, the one root the member may use.
    for text in [
        "CREATE TABLE spark_catalog.default.mine USING parquet AS SELECT 1 AS a",
        "CREATE TABLE spark_catalog.default.mine (a INT) USING parquet",
    ] {
        let end = lab.plain(WRITES_GROUP, text).await?;
        assert!(
            end.as_ref().is_err_and(|m| m.contains(NO_PERMISSION)),
            "{text}: {end:?}\n{}",
            lab.log()
        );
    }
    Ok(())
}

/// WR1-a's whole path: a statement in a session that may write changes a table when its owner holds `WRITE` on it, and
/// nothing when they only read it, although the engine's role is the same for both. What names a path, client code or
/// the engine's own catalog is refused for everybody.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_statement_that_may_write_writes_what_its_owner_s_grants_allow() -> TestResult {
    let lab = Lab::new(&["lab"], false).await?;
    lab.post("/namespaces", &serde_json::json!({"namespace": ["n"]}))
        .await?;
    lab.post(
        "/namespaces/n/tables",
        &serde_json::json!({"name": "t", "schema": {"type": "struct", "schema-id": 0, "fields": [
            {"id": 1, "name": "a", "required": false, "type": "long"}]}}),
    )
    .await?;
    let ben = lab.person("ben").await?;
    lab.grant(ben, "USE", "catalog", "lab").await?;
    lab.grant(ben, "USE", "schema", "n").await?;
    lab.grant(ben, "READ", "table", "t").await?;
    let rows = async |expected: u32| -> TestResult {
        let text = format!("SELECT assert_true(count(*) = {expected}) FROM lab.n.t");
        let end = lab.writing(ben, &text).await?;
        assert!(
            matches!(end, Outcome::Ended(Progress::Succeeded { .. })),
            "{text}: {end:?}\n{}",
            lab.log()
        );
        Ok(())
    };
    let failure = |end: Outcome| match end {
        Outcome::Refused(f) | Outcome::Ended(Progress::Failed(f)) => Ok(f),
        other => Err(format!("ran: {other:?}")),
    };

    let insert = "INSERT INTO lab.n.t VALUES (1)";
    rows(0).await?;
    let refused = failure(lab.writing(ben, insert).await?)?;
    // The catalog's answer, not the engine's: to the engine both people are writers.
    assert!(
        refused.message.contains("403"),
        "{refused:?} {}",
        refused.message
    );
    rows(0).await?;
    lab.grant(ben, "WRITE", "table", "t").await?;
    let end = lab.writing(ben, insert).await?;
    assert!(
        matches!(end, Outcome::Ended(Progress::Succeeded { .. })),
        "{end:?}\n{}",
        lab.log()
    );
    rows(1).await?;

    let lake = lab.lake.display();
    for text in [
        format!(
            "CREATE TABLE spark_catalog.default.mine USING parquet LOCATION '{lake}/mine' AS SELECT 1 AS a"
        ),
        format!(
            "CREATE TABLE spark_catalog.default.mine (a INT) USING parquet LOCATION '{lake}/mine'"
        ),
        format!("INSERT INTO lab.n.t SELECT * FROM parquet.`{lake}`"),
        format!("INSERT OVERWRITE DIRECTORY '{lake}/out' USING parquet SELECT 1 AS a"),
        "SET spark.sql.ansi.enabled=false".to_owned(),
    ] {
        // As asha, who holds every grant.
        let f = failure(lab.writing(lab.asha, &text).await?)?;
        assert_eq!(f.class, NOT_BY_NAME, "{text}: {f:?} {}", f.message);
    }
    // No path named. Client code is refused by its own class. The engine's own catalog would write in its warehouse, where
    // the principal has no grant: a member may use one root only.
    for (text, class) in [
        (
            "CREATE TEMPORARY FUNCTION f AS 'com.example.F'",
            "KRISHIV_JVM_FUNCTION_UNSUPPORTED",
        ),
        (
            "CREATE TABLE spark_catalog.default.mine USING parquet AS SELECT 1 AS a",
            NO_PERMISSION,
        ),
        (
            "CREATE TABLE spark_catalog.default.mine (a INT) USING parquet",
            NO_PERMISSION,
        ),
    ] {
        let f = failure(lab.writing(lab.asha, text).await?)?;
        assert_eq!(f.class, class, "{text}: {f:?} {}", f.message);
        assert!(!f.message.contains("file:"), "{text}: {}", f.message);
    }
    rows(1).await
}
