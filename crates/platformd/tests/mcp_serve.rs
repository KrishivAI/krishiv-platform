// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An agent's whole way in through `platformd serve`, over its public listener: a client registers itself, a person
//! signed in to the console consents, the client changes the code for a token, opens an MCP session at the workspace's
//! address, lists the tools and calls one. The same token opens nothing at another workspace, and nothing at all after
//! the person signed out everywhere. An agent with a credential of its own gets there without a person, until it is
//! suspended.
//!
//! One test drives the sign-in with the MCP client libraries of LangChain and LlamaIndex (`tests/mcp-clients`), over
//! plain HTTP on loopback as a local install serves it. It is ignored unless asked for, and needs `uv`:
//! `cargo nextest run -p platformd --run-ignored only -E 'test(mcp_client_libraries)'`.
//!
//! The last test runs a real `SELECT`, on a compute `serve` starts itself. It is ignored unless asked for:
//! `KRISHIV_PLATFORM_TEST_ENGINE=<krishiv binary> cargo nextest run -p platformd --run-ignored only -E 'binary(mcp_serve)'`.

use std::error::Error;
use std::net::SocketAddr;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use krishiv_platform_api::CSRF_HEADER;
use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::backend::EngineArtifact;
use krishiv_platform_computes::local::LocalConfig;
use krishiv_platform_identity::authority::{Authority, Issued, ListenerNames};
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PersonId, PlatformId as _, WorkspaceId};
use platformd::compute_loop::{Computes, LocalComputes};
use platformd::compute_specs::MemberEngine;
use platformd::init::{self, parse_args};
use platformd::programs_tls::ProgramsTlsConfig;
use platformd::serve::{ServeConfig, ServeError, start};
use platformd::settings_file::{JobSettings, MailSettings};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CONSOLE_URL: &str = "https://console.krishiv.test";
const PROGRAMS_NAME: &str = "platformd-programs";
/// The address the client registers, and the one it listens on this time (the port may differ).
const REGISTERED: &str = "http://127.0.0.1/callback";
const REDIRECT: &str = "http://127.0.0.1:50123/callback";
/// RFC 7636 appendix B.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

struct Answer {
    status: u16,
    head: String,
    body: String,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }

    fn json(&self) -> Result<Value, Box<dyn Error>> {
        serde_json::from_str(&self.body)
            .map_err(|e| format!("{e}: {} {}", self.status, self.body).into())
    }

    /// The text of a tool's answer.
    fn tool_text(&self) -> Result<String, Box<dyn Error>> {
        let body = self.json()?;
        Ok(body["result"]["content"][0]["text"]
            .as_str()
            .ok_or_else(|| format!("no tool text: {body}"))?
            .to_owned())
    }
}

/// A `serve` with its compute loop (which makes the key MCP tokens are signed with), set up as an installer does it,
/// and a person signed in to its console.
struct World {
    db: TestDb,
    base: PathBuf,
    public: SocketAddr,
    /// The address the console and the MCP routes are reached at.
    url: String,
    /// The program-internal TLS listener.
    programs_tls: SocketAddr,
    stop: oneshot::Sender<()>,
    running: JoinHandle<Result<(), ServeError>>,
    org: Uuid,
    ws: Uuid,
    cookie: String,
}

fn config(
    db: &TestDb,
    base: &Path,
    engine: &str,
    ports: RangeInclusive<u16>,
) -> Result<ServeConfig, Box<dyn Error>> {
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
        programs_tls: Some(ProgramsTlsConfig {
            addr: any,
            names: ListenerNames::parse(PROGRAMS_NAME)?,
            root_file: Some(base.join("root.pem")),
        }),
        router: None,
        sandboxes: None,
        authority_dir: Some(base.join("authority")),
        root_key: None,
        admission: Admission::default(),
        backup: platformd::backup::targets::BackupSettings::default(),
        limits: RequestLimits::default(),
        jobs: JobSettings::default(),
        mail: MailSettings::default(),
        compute: Default::default(),
        computes: Some(Computes::Local(LocalComputes {
            engine: MemberEngine {
                artifact: EngineArtifact::Binary(engine.into()),
                version: "0.3.1".into(),
                member_id: false,
                catalogs: false,
                access_check: false,
                statements: false,
                pipelines: false,
                foreign: None,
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
        })),
        storage_root: None,
        samples_dir: None,
        mcp_spool_dir: Some(base.join("mcp-spool")),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
    })
}

impl World {
    async fn new(engine: &str, ports: RangeInclusive<u16>) -> Result<Self, Box<dyn Error>> {
        let any = "127.0.0.1:0".parse()?;
        Self::at(CONSOLE_URL.to_owned(), any, engine, ports).await
    }

    /// As [`Self::new`], served on `listen` with `url` as the console's address.
    async fn at(
        url: String,
        listen: SocketAddr,
        engine: &str,
        ports: RangeInclusive<u16>,
    ) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let base = std::env::temp_dir().join(format!("platformd-mcp-{}", Uuid::new_v4()));
        std::fs::create_dir(&base)?;

        let args = parse_args(["--print-link".to_owned()])?;
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        init::run(&db.store, &args, &url, &mut stdout, &mut stderr).await?;
        let printed = String::from_utf8(stdout)?;
        let code = printed
            .split_whitespace()
            .find_map(|word| word.strip_prefix(&format!("{url}/setup/")))
            .ok_or("no setup link")?
            .to_owned();

        let mut config = config(&db, &base, engine, ports)?;
        config.public = listen;
        config.console_url.clone_from(&url);
        let started = start(&config).await?;
        let public = started.public_addr()?;
        let programs_tls = started.programs_tls_addr()?.ok_or("no programs listener")?;
        let (stop, stopped) = oneshot::channel::<()>();
        let running = tokio::spawn(started.run(async move {
            let _ = stopped.await;
        }));

        let body = json!({
            "code": code, "organization": "Acme", "name": "Asha", "email": "asha@example.com",
            "password": "a long enough passphrase 1",
        });
        let answer = http(
            public,
            "POST",
            "/api/v1/auth/setup",
            &[
                ("content-type", "application/json"),
                ("origin", url.as_str()),
                ("host", host_of(&url)),
            ],
            &body.to_string(),
        )
        .await?;
        assert_eq!(answer.status, 200, "{}", answer.body);

        let mut admin = db.connect_admin().await?;
        let (org, person): (Uuid, Uuid) =
            sqlx::query_as("SELECT org_id, id FROM principals WHERE email = 'asha@example.com'")
                .fetch_one(&mut admin)
                .await?;
        let ws: Uuid =
            sqlx::query_scalar("SELECT id FROM workspaces WHERE org_id = $1 AND name = 'default'")
                .bind(org)
                .fetch_one(&mut admin)
                .await?;
        // The link's session may only enrol a second factor; this is the one a finished sign-in opens.
        let mut tx = db.store.organization(org).await?;
        let origin = Origin {
            client: None,
            address: None,
        };
        let opened = session::open(&mut tx, org, person, Stage::Full, &origin).await?;
        tx.commit().await?;
        let cookie = format!("{}={}", session::COOKIE, opened.text.expose());
        Ok(Self {
            db,
            base,
            public,
            url,
            programs_tls,
            stop,
            running,
            org,
            ws,
            cookie,
        })
    }

    async fn stop(self) -> TestResult {
        let _ = self.stop.send(());
        tokio::time::timeout(Duration::from_secs(30), self.running).await???;
        std::fs::remove_dir_all(&self.base)?;
        Ok(())
    }

    /// A request of the console's page.
    async fn console(&self, path: &str, body: &Value) -> Result<Answer, Box<dyn Error>> {
        let csrf = CSRF_HEADER;
        let headers = [
            ("content-type", "application/json"),
            ("origin", self.url.as_str()),
            ("host", host_of(&self.url)),
            ("cookie", self.cookie.as_str()),
            (csrf.as_str(), "1"),
        ];
        http(self.public, "POST", path, &headers, &body.to_string()).await
    }

    /// The `resource` that the answer to a call without a token at `path` leads a client to.
    async fn advertised(&self, path: &str) -> Result<String, Box<dyn Error>> {
        let answer = http(
            self.public,
            "POST",
            path,
            &[
                ("content-type", "application/json"),
                ("host", host_of(&self.url)),
            ],
            &initialize().to_string(),
        )
        .await?;
        assert_eq!(answer.status, 401, "{}", answer.body);
        let challenge = answer.header("www-authenticate").ok_or("no challenge")?;
        let metadata = challenge
            .split_once("resource_metadata=\"")
            .and_then(|(_, rest)| rest.split_once('"'))
            .ok_or_else(|| format!("no metadata address: {challenge}"))?
            .0;
        let path = metadata
            .strip_prefix(&self.url)
            .ok_or_else(|| format!("another origin: {metadata}"))?;
        let headers = [("host", host_of(&self.url))];
        let answer = http(self.public, "GET", path, &headers, "").await?;
        assert_eq!(answer.status, 200, "{}", answer.body);
        let body = answer.json()?;
        Ok(body["resource"].as_str().ok_or("no resource")?.to_owned())
    }

    /// As a client given only the address `path`: finds where to sign in, registers, has the person consent and changes
    /// the code for an access token.
    async fn sign_in(&self, path: &str) -> Result<String, Box<dyn Error>> {
        let resource = self.advertised(path).await?;
        assert_eq!(resource, format!("{}{path}", self.url));
        let body = json!({"client_name": "Editor", "redirect_uris": [REGISTERED]});
        let answer = http(
            self.public,
            "POST",
            "/api/v1/auth/clients",
            &[
                ("content-type", "application/json"),
                ("host", host_of(&self.url)),
            ],
            &body.to_string(),
        )
        .await?;
        assert_eq!(answer.status, 201, "{}", answer.body);
        let client = answer.json()?["client_id"]
            .as_str()
            .ok_or("no client_id")?
            .to_owned();

        // The signer is there once the compute loop has started; until then the token route answers 503 and the code,
        // not looked at, could be used again. A new consent each time keeps the test apart from that.
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let consent = json!({
                "request": {
                    "response_type": "code", "client_id": client, "redirect_uri": REDIRECT,
                    "code_challenge": CHALLENGE, "code_challenge_method": "S256",
                    "resource": resource, "state": "s1",
                },
                "allow": true,
            });
            let answer = self.console("/api/v1/me/client-consent", &consent).await?;
            assert_eq!(answer.status, 200, "{}", answer.body);
            let body = answer.json()?;
            let back = body["redirect_to"].as_str().ok_or("no redirect_to")?;
            let code = back
                .split(['?', '&'])
                .find_map(|pair| pair.strip_prefix("code="))
                .ok_or_else(|| format!("no code: {back}"))?;
            let form = [
                ("grant_type", "authorization_code"),
                ("client_id", &client),
                ("resource", &resource),
                ("code", code),
                ("redirect_uri", REDIRECT),
                ("code_verifier", VERIFIER),
            ]
            .map(|(key, value)| format!("{key}={}", encode(value)))
            .join("&");
            let answer = http(
                self.public,
                "POST",
                "/api/v1/auth/mcp-token",
                &[
                    ("content-type", "application/x-www-form-urlencoded"),
                    ("host", host_of(&self.url)),
                ],
                &form,
            )
            .await?;
            if answer.status == 503 && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
            assert_eq!(answer.status, 200, "{}", answer.body);
            let body = answer.json()?;
            return Ok(body["access_token"]
                .as_str()
                .ok_or("no access_token")?
                .to_owned());
        }
    }

    /// An agent of the signed-in person's, admitted to the workspace: its address, and a credential's id and secret.
    async fn agent(&self) -> Result<(String, String, String), Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        let person: Uuid =
            sqlx::query_scalar("SELECT id FROM principals WHERE email = 'asha@example.com'")
                .fetch_one(&mut admin)
                .await?;
        let body = json!({
            "name": "Support", "purpose": "Answers questions.",
            "owner": {"kind": "person", "id": PersonId::from_uuid(person).to_string()},
        });
        let answer = self.console("/api/v1/org/agents", &body).await?;
        assert_eq!(answer.status, 201, "{}", answer.body);
        let made = answer.json()?;
        let id = made["id"].as_str().ok_or("no agent id")?;
        let uri = format!("/api/v1/org/agents/{id}");

        let members = format!("/api/v1/w/{}/agents", WorkspaceId::from_uuid(self.ws));
        let answer = self.console(&members, &json!({"agent": id})).await?;
        assert!(
            (200..300).contains(&answer.status),
            "{} {}",
            answer.status,
            answer.body
        );
        let answer = self
            .console(&format!("{uri}/credentials"), &json!({}))
            .await?;
        assert_eq!(answer.status, 201, "{}", answer.body);
        let made = answer.json()?;
        let field = |name: &str| {
            made[name]
                .as_str()
                .map(str::to_owned)
                .ok_or("no credential")
        };
        Ok((uri, field("client_id")?, field("client_secret")?))
    }

    /// The token route's answer to an agent that signs in with its own credential at the workspace's address, asked
    /// again while the signer is not there yet.
    async fn agent_sign_in(&self, id: &str, secret: &str) -> Result<Answer, Box<dyn Error>> {
        let resource = self.advertised("/w/default/mcp").await?;
        let form = [
            ("grant_type", "client_credentials"),
            ("client_id", id),
            ("client_secret", secret),
            ("resource", &resource),
        ]
        .map(|(key, value)| format!("{key}={}", encode(value)))
        .join("&");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let answer = http(
                self.public,
                "POST",
                "/api/v1/auth/mcp-token",
                &[("content-type", "application/x-www-form-urlencoded")],
                &form,
            )
            .await?;
            if answer.status != 503 || Instant::now() >= deadline {
                return Ok(answer);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn mcp(
        &self,
        path: &str,
        token: &str,
        session: Option<&str>,
        body: Value,
    ) -> Result<Answer, Box<dyn Error>> {
        let bearer = format!("Bearer {token}");
        let mut headers = vec![
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
            ("authorization", bearer.as_str()),
        ];
        headers.extend(session.map(|id| ("mcp-session-id", id)));
        http(self.public, "POST", path, &headers, &body.to_string()).await
    }

    /// Opens a session at the workspace's address and names it.
    async fn open(&self, token: &str) -> Result<String, Box<dyn Error>> {
        let answer = self
            .mcp("/w/default/mcp", token, None, initialize())
            .await?;
        assert_eq!(answer.status, 200, "{}", answer.body);
        Ok(answer
            .header("mcp-session-id")
            .ok_or("no session id")?
            .to_owned())
    }
}

fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"},
        },
    })
}

fn run_query(arguments: &Value) -> Value {
    json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": "run_query", "arguments": arguments},
    })
}

/// A value of a form body, everything but the unreserved characters escaped.
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The `host` header of the console's address.
fn host_of(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, host)| host)
}

/// One request on a connection of its own, to the console's own host unless `headers` name another.
async fn http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Result<Answer, Box<dyn Error>> {
    let mut text = format!(
        "{method} {path} HTTP/1.1\r\nconnection: close\r\ncontent-length: {}\r\n",
        body.len()
    );
    if !headers.iter().any(|(name, _)| *name == "host") {
        text.push_str("host: console.krishiv.test\r\n");
    }
    for (name, value) in headers {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    text.push_str("\r\n");
    text.push_str(body);
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(text.as_bytes()).await?;
    let mut answer = Vec::new();
    tokio::time::timeout(Duration::from_secs(60), stream.read_to_end(&mut answer)).await??;
    let answer = String::from_utf8(answer)?;
    let (head, body) = answer.split_once("\r\n\r\n").ok_or("no header end")?;
    let status = head.split(' ').nth(1).ok_or("no status")?.parse()?;
    Ok(Answer {
        status,
        head: head.to_owned(),
        body: body.to_owned(),
    })
}

/// The status of one request over the program listener, trusting `root` and presenting `client` when given; the
/// body of a `POST` is an empty JSON object.
async fn programs_status(
    addr: SocketAddr,
    root: &str,
    client: Option<&Issued>,
    method: &str,
    path: &str,
) -> Result<u16, Box<dyn Error>> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(root.as_bytes()) {
        roots.add(cert?)?;
    }
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots);
    let mut config = match client {
        Some(issued) => {
            let chain = CertificateDer::pem_slice_iter(issued.chain_pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()?;
            let key = PrivateKeyDer::from_pem_slice(issued.key_pem.as_bytes())?;
            builder.with_client_auth_cert(chain, key)?
        }
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let stream = TcpStream::connect(addr).await?;
    let mut stream = TlsConnector::from(std::sync::Arc::new(config))
        .connect(ServerName::try_from(PROGRAMS_NAME)?, stream)
        .await?;
    let (entity, body) = if method == "POST" {
        (
            "content-type: application/json\r\ncontent-length: 2\r\n",
            "{}",
        )
    } else {
        ("", "")
    };
    let request = format!(
        "{method} {path} HTTP/1.1\r\nhost: {PROGRAMS_NAME}\r\nconnection: close\r\n{entity}\r\n{body}"
    );
    stream.write_all(request.as_bytes()).await?;
    let mut head = Vec::new();
    let mut buf = [0_u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buf)).await??;
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
    }
    let head = String::from_utf8_lossy(&head);
    Ok(head.split(' ').nth(1).ok_or("no status")?.parse()?)
}

/// The program listener answers no public or operations route, and the public listener no program route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_program_listener_and_the_public_listener_share_no_route() -> TestResult {
    let w = World::new("/nonexistent/krishiv", 21_530..=21_539).await?;
    // The authority is read after the listener is bound; the root file says when.
    let root_file = w.base.join("root.pem");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !tokio::fs::try_exists(&root_file).await? {
        assert!(Instant::now() < deadline, "no root file");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let root = tokio::fs::read_to_string(&root_file).await?;
    let authority = Authority::open(
        &w.base.join("authority"),
        &w.org.to_string(),
        std::time::SystemTime::now(),
    )?;
    let program = authority.issue_program("platform-mcp", std::time::SystemTime::now())?;

    for path in [
        "/readyz",
        "/livez",
        "/metrics",
        "/api/v1/auth/setup",
        "/.well-known/oauth-protected-resource",
        "/",
    ] {
        for client in [None, Some(&program)] {
            let status = programs_status(w.programs_tls, &root, client, "GET", path).await?;
            assert_eq!(
                status,
                404,
                "{path}, with a certificate: {}",
                client.is_some()
            );
        }
    }
    // The activity route is on the program socket only. The statement route shows that a served one is not a 404.
    for (path, served) in [
        ("/internal/v1/mcp/statements", true),
        ("/internal/v1/mcp/activity", false),
    ] {
        let status = programs_status(w.programs_tls, &root, Some(&program), "POST", path).await?;
        assert_eq!(status != 404, served, "{path}: {status}");
    }
    for path in [
        "/internal/v1/mcp/statements",
        "/internal/v1/mcp/reads",
        "/internal/v1/mcp/activity",
    ] {
        let json = [("content-type", "application/json")];
        let answer = http(w.public, "POST", path, &json, "{}").await?;
        assert_eq!(answer.status, 404, "{path}: {}", answer.body);
    }
    w.stop().await
}

/// No engine is needed: the binary named here does not exist, so the default compute never runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_registers_signs_in_and_uses_the_tools_until_the_person_signs_out() -> TestResult {
    let w = World::new("/nonexistent/krishiv", 21_510..=21_519).await?;
    let metadata = "/.well-known/oauth-authorization-server/auth";
    let answer = http(w.public, "GET", metadata, &[], "").await?;
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(answer.json()?["issuer"], format!("{CONSOLE_URL}/auth"));

    // Nobody is signed in yet: the answer says where to begin, and that address is served.
    // `sign_in` follows it.
    let token = w.sign_in("/w/default/mcp").await?;
    let session = w.open(&token).await?;
    let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
    let answer = w
        .mcp("/w/default/mcp", &token, Some(&session), list.clone())
        .await?;
    assert_eq!(answer.status, 200, "{}", answer.body);
    let body = answer.json()?;
    let tools = body["result"]["tools"].as_array().ok_or("no tools")?;
    assert!(tools.iter().any(|t| t["name"] == "run_query"), "{body}");

    // A statement reaches the program-internal route and its answer comes back: here, that no compute is chosen.
    let mut admin = w.db.connect_admin().await?;
    sqlx::query(
        "UPDATE workspace_agent_settings SET default_mcp_compute_id = NULL WHERE workspace_id = $1",
    )
    .bind(w.ws)
    .execute(&mut admin)
    .await?;
    let call = run_query(&json!({"sql": "SELECT 1"}));
    let answer = w
        .mcp("/w/default/mcp", &token, Some(&session), call)
        .await?;
    assert_eq!(answer.status, 200, "{}", answer.body);
    let text = answer.tool_text()?;
    assert!(text.contains("KRISHIV_MCP_NO_COMPUTE"), "{text}");

    // Another page's script, and another name for this address, are refused before the token is read.
    let bearer = format!("Bearer {token}");
    let foreign = [
        ("content-type", "application/json"),
        ("authorization", bearer.as_str()),
        ("origin", "https://evil.example"),
    ];
    let answer = http(
        w.public,
        "POST",
        "/w/default/mcp",
        &foreign,
        &initialize().to_string(),
    )
    .await?;
    assert_eq!(answer.status, 403, "{}", answer.body);

    // The token is for this workspace: refused at another one, and as a bearer of the platform's API.
    let other = Uuid::new_v4();
    let label = format!("ws-{}", other.simple());
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut admin)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'other', 'other', $3, 'local')",
    )
    .bind(w.org)
    .bind(other)
    .bind(&label)
    .execute(&mut admin)
    .await?;
    let answer = w.mcp("/w/other/mcp", &token, None, initialize()).await?;
    assert_eq!(answer.status, 401, "{}", answer.body);
    let api = [("authorization", bearer.as_str())];
    let answer = http(w.public, "GET", "/api/v1/me", &api, "").await?;
    assert_eq!(answer.status, 401, "{}", answer.body);

    // The address with a compute only chooses the compute: the workspace's token works there, and so does a sign-in
    // that starts there.
    let chosen = "/w/default/mcp/c/default";
    for token in [&token, &w.sign_in(chosen).await?] {
        let answer = w.mcp(chosen, token, None, initialize()).await?;
        assert_eq!(answer.status, 200, "{}", answer.body);
    }

    // Signed out everywhere, the person's token ends with the consent, well before its own time.
    let answer = w
        .console("/api/v1/me/sessions:revoke-all", &json!({}))
        .await?;
    assert!(
        (200..300).contains(&answer.status),
        "{} {}",
        answer.status,
        answer.body
    );
    let answer = w
        .mcp("/w/default/mcp", &token, Some(&session), list)
        .await?;
    assert_eq!(answer.status, 401, "{}", answer.body);

    // The statement's call reaches the activity table through the spool.
    let tools: Vec<(String,)> = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let rows: Vec<(String,)> = sqlx::query_as(
                "SELECT tool FROM agent_activity WHERE org_id = $1 AND workspace_id = $2",
            )
            .bind(w.org)
            .bind(w.ws)
            .fetch_all(&mut admin)
            .await?;
            if !rows.is_empty() {
                return Ok::<_, sqlx::Error>(rows);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await??;
    assert_eq!(tools, [("run_query".to_owned(),)]);
    w.stop().await
}

/// No person, browser or consent: the agent's own credential opens the workspace's tools.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_signs_in_with_its_own_credential_and_uses_the_tools_until_it_is_suspended()
-> TestResult {
    let w = World::new("/nonexistent/krishiv", 21_530..=21_539).await?;
    let mut admin = w.db.connect_admin().await?;
    sqlx::query(
        "UPDATE workspace_agent_settings SET default_mcp_compute_id = NULL WHERE workspace_id = $1",
    )
    .bind(w.ws)
    .execute(&mut admin)
    .await?;
    let (uri, id, secret) = w.agent().await?;
    let answer = w.agent_sign_in(&id, &secret).await?;
    assert_eq!(answer.status, 200, "{}", answer.body);
    let body = answer.json()?;
    let token = body["access_token"].as_str().ok_or("no access_token")?;

    // The statement reaches the program-internal route as the agent: the answer is that no compute is chosen.
    let session = w.open(token).await?;
    let call = run_query(&json!({"sql": "SELECT 1"}));
    let answer = w
        .mcp("/w/default/mcp", token, Some(&session), call.clone())
        .await?;
    assert_eq!(answer.status, 200, "{}", answer.body);
    let text = answer.tool_text()?;
    assert!(text.contains("KRISHIV_MCP_NO_COMPUTE"), "{text}");

    // A read through a context tool leaves a row of the agent's activity, and no audit record.
    let audited = "SELECT count(*) FROM audit_records WHERE principal_kind = 'agent'";
    let before: i64 = sqlx::query_scalar(audited).fetch_one(&mut admin).await?;
    let search = json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call",
        "params": {"name": "search_terms", "arguments": {"query": "orders"}}});
    let answer = w
        .mcp("/w/default/mcp", token, Some(&session), search.clone())
        .await?;
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert!(
        answer.json()?["result"]["isError"] != true,
        "{}",
        answer.body
    );
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let rows: Vec<(String,)> = sqlx::query_as(
                "SELECT tool FROM agent_activity WHERE org_id = $1 AND workspace_id = $2 \
                 AND tool = 'search_terms'",
            )
            .bind(w.org)
            .bind(w.ws)
            .fetch_all(&mut admin)
            .await?;
            if !rows.is_empty() {
                return Ok::<_, sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await??;
    let after: i64 = sqlx::query_scalar(audited).fetch_one(&mut admin).await?;
    assert_eq!(after, before);

    // Two calls are made: with a limit of 2 a minute, set now, the next one is refused.
    sqlx::query(
        "INSERT INTO agent_workspace_limits (org_id, workspace_id, agent_id, tool_calls_per_minute, set_by) \
         SELECT org_id, $1, id, 2, id FROM agents WHERE org_id = $2 \
         ON CONFLICT (org_id, workspace_id, agent_id) DO UPDATE SET tool_calls_per_minute = 2",
    )
    .bind(w.ws)
    .bind(w.org)
    .execute(&mut admin)
    .await?;
    let answer = w
        .mcp("/w/default/mcp", token, Some(&session), search)
        .await?;
    let text = answer.tool_text()?;
    assert!(text.contains("KRISHIV_AGENT_LIMIT_EXCEEDED"), "{text}");

    // Suspended, its token ends at once and its credential buys no other.
    let answer = w.console(&format!("{uri}:suspend"), &json!({})).await?;
    assert_eq!(answer.status, 200, "{}", answer.body);
    let answer = w.mcp("/w/default/mcp", token, Some(&session), call).await?;
    assert_eq!(answer.status, 401, "{}", answer.body);
    let answer = w.agent_sign_in(&id, &secret).await?;
    assert!(
        (400..500).contains(&answer.status),
        "{} {}",
        answer.status,
        answer.body
    );
    w.stop().await
}

/// The process of a member `serve` started under `base`, to end with the test: a stopping `serve` leaves its members
/// running, for the next one.
fn member_pid(base: &Path, member: Uuid) -> Option<i32> {
    let state = std::fs::read(base.join(format!("computes/{member}/state.json"))).ok()?;
    let state: Value = serde_json::from_slice(&state).ok()?;
    i32::try_from(state["pid"].as_i64()?).ok()
}

/// INT-P3: each library is given only the workspace's MCP address; it finds where to sign in from what the platform
/// serves, registers, signs a person in and calls a read tool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs uv (tests/mcp-clients)"]
async fn mcp_client_libraries_sign_in_and_call_a_read_tool() -> TestResult {
    // The libraries follow the addresses the platform serves, so the console's address has to be the listener's.
    let listen = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let url = format!("http://{listen}");
    let w = World::at(url, listen, "/nonexistent/krishiv", 21_540..=21_549).await?;
    let path = "/w/default/mcp";
    // Waits for the token signer: a library does not try a refused code again.
    w.sign_in(path).await?;

    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mcp-clients");
    let mut client = tokio::process::Command::new("uv");
    client
        .args(["run", "--locked", "--project"])
        .arg(&project)
        .arg("python")
        .arg(project.join("clients.py"))
        .env("MCP_URL", format!("{}{path}", w.url))
        .env("CONSOLE_URL", &w.url)
        .env("SESSION_COOKIE", &w.cookie)
        .kill_on_drop(true);
    let status = tokio::time::timeout(Duration::from_secs(300), client.status()).await??;
    assert!(status.success(), "tests/mcp-clients/clients.py: {status}");
    w.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_signed_in_client_runs_a_select_on_a_real_engine() -> TestResult {
    let engine = std::env::var("KRISHIV_PLATFORM_TEST_ENGINE")?;
    let w = World::new(&engine, 21_520..=21_529).await?;
    let mut admin = w.db.connect_admin().await?;
    let mut members: Vec<Uuid> = Vec::new();
    let result = select(&w, &mut admin, &mut members).await;
    let base = w.base.clone();
    let pids: Vec<i32> = members
        .iter()
        .filter_map(|member| member_pid(&base, *member))
        .collect();
    let stopped = w.stop().await;
    for pid in pids {
        std::process::Command::new("kill")
            .arg(pid.to_string())
            .status()?;
    }
    result.and(stopped)
}

async fn select(w: &World, admin: &mut sqlx::PgConnection, members: &mut Vec<Uuid>) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let row: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT m.id, m.state FROM compute_members m \
             JOIN computes c ON c.org_id = m.org_id AND c.id = m.compute_id \
             WHERE c.name = 'default' ORDER BY m.created_at DESC LIMIT 1",
        )
        .fetch_optional(&mut *admin)
        .await?;
        if let Some((id, state)) = row {
            if !members.contains(&id) {
                members.push(id);
            }
            match state.as_str() {
                "running" => break,
                "failed" => return Err("the default compute did not start".into()),
                _ => {}
            }
        }
        if Instant::now() > deadline {
            return Err("the default compute is not running after 120 s".into());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let token = w.sign_in("/w/default/mcp").await?;
    let session = w.open(&token).await?;
    let call = run_query(&json!({"sql": "SELECT 40 + 2 AS answer"}));
    let answer = w
        .mcp("/w/default/mcp", &token, Some(&session), call)
        .await?;
    let text = answer.tool_text()?;
    assert!(text.contains("answer") && text.contains("42"), "{text}");
    Ok(())
}
