// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The install authority against a real `krishiv server` (HQ1-2 a): the member runs with its authority-issued
//! server certificate and [`MemberTrust::settings`], `platformd`'s program certificate runs a statement as its
//! owner, and the member's own server leaf is refused as a client (it is not under the program issuing
//! certificate). The manager certificate is answered on the admin service and acts for nobody, and no Flight SQL is
//! served. It cancels a query by its session and id. `alerts` has the dashboards and the alerts over such a server. Ignored by default (a pull request's CI has
//! no engine binary); the nightly `real-engine` job runs it, or by hand
//! `KRISHIV_PLATFORM_TEST_ENGINE=<krishiv binary> cargo nextest run -p platformd --run-ignored only -E 'binary(real_engine_authority)'`.

use std::error::Error;
use std::io::Write as _;
use std::net::{SocketAddr, TcpListener};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use krishiv_platform_computes::backend::MemberId;
use krishiv_platform_computes::local::server_name;
use krishiv_platform_computes::statement_api::{
    ConnectEngine, Progress, StatementEngine, Submission, Submitted, Target,
};
use krishiv_platform_engine_client::{AdminClient, CERTIFICATE_NAME, TlsMaterial};
use krishiv_platform_identity::authority::{
    AdminTrust, Authority, CLIENT_CA_PATH, ISSUER_LIFE, Issued, LOCK_WAIT, MemberTrust,
    ROLE_MANAGER, ROLE_STATEMENTS, StatementsCertificate,
};
use platformd::program_engine::tls_source;
use uuid::Uuid;

#[path = "real_engine_authority/alerts.rs"]
mod alerts;

type TestResult = Result<(), Box<dyn Error>>;

/// How a raw connection ended, and the certificates the server presented (DER).
type Handshake = (Option<rustls::Error>, Vec<Vec<u8>>);

const MEMBER: &str = "member-1";
const LONG: Duration = Duration::from_secs(20);

/// The server and its directory; both end with the test.
struct Server {
    child: Child,
    dir: PathBuf,
    /// Spark Connect.
    address: SocketAddr,
    /// The admin service.
    admin: SocketAddr,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A member engine given exactly what the start path gives it: its server certificate and the member trust.
async fn start(
    authority: &Authority,
    name: &str,
    now: SystemTime,
) -> Result<Server, Box<dyn Error>> {
    start_with(
        authority,
        name,
        now,
        authority.member_trust(AdminTrust::Both),
    )
    .await
}

/// As [`start`], with `trust` in place of the start path's.
async fn start_with(
    authority: &Authority,
    name: &str,
    now: SystemTime,
    trust: MemberTrust,
) -> Result<Server, Box<dyn Error>> {
    let binary = std::env::var("KRISHIV_PLATFORM_TEST_ENGINE")?;
    let dir = std::env::temp_dir().join(format!("krishiv-real-authority-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    let server = authority.issue_member_server(
        name,
        &krishiv_platform_identity::authority::ListenerNames::default(),
        now,
    )?;
    let MemberTrust {
        program_ca_pem,
        settings,
    } = trust;
    std::fs::write(dir.join("member.pem"), &server.chain_pem)?;
    // The engine refuses a key file that group or others can read.
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join("member.key"))?
        .write_all(server.key_pem.as_bytes())?;
    std::fs::write(dir.join("client-ca.pem"), program_ca_pem)?;
    let client_ca = dir.join("client-ca.pem").display().to_string();
    // Both listeners are held until both ports are read, so the two ports differ; both close before the engine binds.
    let (connect, admin) = {
        let held = (
            TcpListener::bind("127.0.0.1:0")?,
            TcpListener::bind("127.0.0.1:0")?,
        );
        (held.0.local_addr()?, held.1.local_addr()?)
    };
    let log = std::fs::File::create(dir.join("log"))?;
    let mut command = Command::new(binary);
    command
        .arg("server")
        .args(["--host", "127.0.0.1"])
        .args(["--port", &admin.port().to_string()])
        .args(["--connect-port", &connect.port().to_string()]);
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
    for (key, value) in tls.into_iter().chain(settings) {
        let value = value.replace(CLIENT_CA_PATH, &client_ca);
        command.args(["--conf", &format!("{key}={value}")]);
    }
    let child = command
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    let mut server = Server {
        child,
        dir,
        address: connect,
        admin,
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
    let log = std::fs::read_to_string(server.dir.join("log"))?;
    Err(format!("the server did not listen: {log}").into())
}

/// `cert` and its key for [`MEMBER`], anchored at the authority's root.
fn material(authority: &Authority, cert: &Issued) -> TlsMaterial {
    TlsMaterial {
        ca_pem: authority.root_pem().to_owned(),
        cert_pem: cert.chain_pem.clone(),
        key_pem: cert.key_pem.clone(),
        domain: MEMBER.to_owned(),
    }
}

/// A client presenting `cert`, anchored at the authority's root.
fn engine(authority: &Authority, cert: &Issued) -> ConnectEngine {
    let tls = material(authority, cert);
    ConnectEngine::new(Arc::new(move |_| Ok(tls.clone())), Duration::from_secs(1))
}

/// A raw TLS connection presenting `cert`: `None` when the server sent its first bytes (HTTP/2 settings) after the
/// handshake, else the TLS error it ended with; with it, the certificates the server presented.
fn handshake(
    authority: &Authority,
    cert: &Issued,
    address: SocketAddr,
) -> Result<Handshake, Box<dyn Error>> {
    use rustls::pki_types::pem::PemObject as _;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
    use std::io::Read as _;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    for der in CertificateDer::pem_slice_iter(authority.root_pem().as_bytes()) {
        roots.add(der?)?;
    }
    let chain =
        CertificateDer::pem_slice_iter(cert.chain_pem.as_bytes()).collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_slice(cert.key_pem.as_bytes())?;
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_client_auth_cert(chain, key)?;
    let mut config = config;
    config.alpn_protocols = vec![b"h2".to_vec()];
    let connection =
        rustls::ClientConnection::new(Arc::new(config), ServerName::try_from(MEMBER)?.to_owned())?;
    let socket = std::net::TcpStream::connect(address)?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut stream = rustls::StreamOwned::new(connection, socket);
    stream.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")?;
    let mut first = [0_u8; 9];
    let read = stream.read(&mut first);
    let shown = stream
        .conn
        .peer_certificates()
        .unwrap_or_default()
        .iter()
        .map(|der| der.to_vec())
        .collect();
    match read {
        Ok(n) if n > 0 => Ok((None, shown)),
        Ok(_) => Err("the server closed the connection without an alert".into()),
        Err(e) => match e
            .into_inner()
            .map(|inner| inner.downcast::<rustls::Error>())
        {
            Some(Ok(tls)) => Ok((Some(*tls), shown)),
            Some(Err(other)) => Err(other),
            None => Err("an I/O error without a TLS cause".into()),
        },
    }
}

fn submission(server: &Server, text: &str) -> Submission {
    Submission {
        target: Target {
            member_id: Uuid::new_v4(),
            address: server.address.to_string(),
            principal: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            operation_id: Uuid::new_v4(),
            mode: krishiv_platform_engine_client::SessionMode::Read,
            engine_handle: None,
            act_as: None,
        },
        text: text.to_owned(),
        catalog: None,
        schema: None,
        parameters: Default::default(),
        trace: None,
    }
}

#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn the_authority_s_certificates_run_a_statement_and_a_member_leaf_is_no_client() -> TestResult
{
    let now = SystemTime::now();
    let authority = Authority::create("install-test", now)?;
    let server = start(&authority, MEMBER, now).await?;

    // The program certificate is a client the engine knows and acts for the statement's owner.
    let program = engine(&authority, &authority.issue_program(ROLE_STATEMENTS, now)?);
    // `assert_true` fails the statement unless it runs as its owner (result pages are not wired over Connect yet).
    let mut s = submission(&server, "");
    s.text = format!(
        "SELECT assert_true(current_user() = '{}')",
        s.target.principal
    );
    assert_eq!(
        program.submit(&s).await?,
        Submitted::Accepted {
            engine_handle: None
        }
    );
    let end = program.progress(&s.target, LONG).await?;
    assert!(matches!(end, Progress::Succeeded { .. }), "{end:?}");
    // The check can fail: another user is refused.
    let mut other = submission(&server, "");
    other.text = format!("SELECT assert_true(current_user() = '{}')", Uuid::new_v4());
    let failed = match program.submit(&other).await? {
        Submitted::Refused(_) => true,
        _ => matches!(
            program.progress(&other.target, LONG).await?,
            Progress::Failed(_)
        ),
    };
    assert!(failed, "assert_true passed for another user");

    // A member's server leaf (another issuer, serverAuth only) is refused as a client.
    let member = engine(
        &authority,
        &authority.issue_member_server(
            MEMBER,
            &krishiv_platform_identity::authority::ListenerNames::default(),
            now,
        )?,
    );
    let s = submission(&server, "SELECT 1");
    let seen = member.submit(&s).await;
    assert!(
        seen.is_err(),
        "a member leaf was taken as a client: {seen:?}"
    );
    // The cause is the server's refusal of the certificate (a TLS alert), not any other failure; the program
    // certificate, on the same raw connection, gets the server's first bytes.
    let program = authority.issue_program(ROLE_STATEMENTS, now)?;
    let member = authority.issue_member_server(
        MEMBER,
        &krishiv_platform_identity::authority::ListenerNames::default(),
        now,
    )?;
    assert_eq!(handshake(&authority, &program, server.address)?.0, None);
    let (alert, _) = handshake(&authority, &member, server.address)?;
    // A certificate refusal (the engine answers `unsupported_certificate`: serverAuth only, not under its anchor).
    assert!(
        matches!(
            alert,
            Some(rustls::Error::AlertReceived(
                rustls::AlertDescription::UnsupportedCertificate
                    | rustls::AlertDescription::UnknownCA
                    | rustls::AlertDescription::BadCertificate
            ))
        ),
        "{alert:?}"
    );
    Ok(())
}

/// The cancel of a query on the admin listener: the one of the session it names, and only that one. With the manager
/// certificate, which new members are managed with, and the statements certificate, which older ones are.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_query_is_cancelled_by_its_session_and_id() -> TestResult {
    let now = SystemTime::now();
    let authority = Authority::create("install-test", now)?;
    let program = engine(&authority, &authority.issue_program(ROLE_STATEMENTS, now)?);
    for (role, trust) in [
        (ROLE_MANAGER, AdminTrust::Manager),
        (ROLE_STATEMENTS, AdminTrust::Both),
    ] {
        let server = start_with(&authority, MEMBER, now, authority.member_trust(trust)).await?;
        let cert = authority.issue_program(role, now)?;
        let admin = AdminClient::connect_lazy(
            &server.admin.to_string(),
            Some(&material(&authority, &cert)),
        )?;
        cancels(&server, &program, &admin)
            .await
            .map_err(|e| format!("{role}: {e}"))?;
    }
    Ok(())
}

async fn cancels(server: &Server, program: &ConnectEngine, admin: &AdminClient) -> TestResult {
    let long = submission(
        server,
        "SELECT count(*) FROM range(0, 4000000) a JOIN range(0, 4000000) b ON a.id + b.id = -1",
    );
    assert!(matches!(
        program.submit(&long).await?,
        Submitted::Accepted { .. }
    ));
    let principal = long.target.principal.to_string();
    // The engine lists a query shortly after it took it, under its own id of the session.
    let mut found = None;
    for _ in 0..100 {
        found = admin
            .queries()
            .await?
            .into_iter()
            .find(|q| q.principal == principal);
        if found.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let found = found.ok_or("the query is not listed")?;
    let (session, query) = (found.session_id, found.query_id);

    let another = Uuid::new_v4().to_string();
    assert!(!admin.cancel_query(&another, &query).await?);
    assert!(!admin.cancel_query(&session, &another).await?);
    assert_eq!(
        program.progress(&long.target, Duration::ZERO).await?,
        Progress::Running
    );
    assert!(admin.cancel_query(&session, &query).await?);
    // The engine's class for a query that an operator stopped.
    let end = program.progress(&long.target, LONG).await?;
    assert!(
        matches!(&end, Progress::Failed(e) if e.class == "KRISHIV_QUERY_KILLED"),
        "{end:?}"
    );
    Ok(())
}

/// The gRPC status a call of `path` with an empty message ends with, `cert` presented.
async fn status_of(
    authority: &Authority,
    cert: &Issued,
    address: SocketAddr,
    path: &str,
) -> Result<Option<tonic::Code>, Box<dyn Error>> {
    use http_body_util::BodyExt as _;
    use tonic::transport::{Certificate, ClientTlsConfig, Endpoint, Identity};
    use tower::ServiceExt as _;
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(authority.root_pem()))
        .identity(Identity::from_pem(&cert.chain_pem, &cert.key_pem))
        .domain_name(MEMBER);
    let channel = Endpoint::from_shared(format!("https://{address}"))?
        .tls_config(tls)?
        .connect()
        .await?;
    // One uncompressed message of no bytes.
    let message = http_body_util::Full::new(bytes::Bytes::from_static(&[0; 5]));
    let request = http::Request::post(format!("https://{address}{path}"))
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .body(tonic::body::Body::new(message))?;
    let answer = channel.oneshot(request).await?;
    let code = |h: &http::HeaderMap| {
        h.get("grpc-status")
            .map(|code| tonic::Code::from_bytes(code.as_bytes()))
    };
    // A refusal has its status in the headers, a stream that ran has it in the trailers.
    if let Some(refused) = code(answer.headers()) {
        return Ok(Some(refused));
    }
    let body = answer.into_body().collect().await?;
    Ok(body.trailers().and_then(code))
}

#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn the_manager_certificate_manages_the_member_and_acts_for_nobody() -> TestResult {
    let now = SystemTime::now();
    let authority = Authority::create("install-test", now)?;
    let server = start(&authority, MEMBER, now).await?;
    let manager = authority.issue_program(ROLE_MANAGER, now)?;
    let statements = authority.issue_program(ROLE_STATEMENTS, now)?;

    // Both certificates are answered on the admin service; a member's own leaf is not.
    let admin = |cert: &Issued| {
        AdminClient::connect_lazy(&server.admin.to_string(), Some(&material(&authority, cert)))
    };
    for cert in [&manager, &statements] {
        let client = admin(cert)?;
        client.version().await?;
        client.resource_groups().await?;
    }
    let leaf = authority.issue_member_server(
        MEMBER,
        &krishiv_platform_identity::authority::ListenerNames::default(),
        now,
    )?;
    assert!(admin(&leaf)?.version().await.is_err());

    // The manager acts for nobody: the engine's own refusal, where the statements certificate is accepted.
    let s = submission(&server, "SELECT 1");
    let refused = engine(&authority, &manager).submit(&s).await?;
    assert!(
        format!("{refused:?}").contains("KRISHIV_AUTH_IMPERSONATION_DENIED")
            && matches!(refused, Submitted::Refused(_)),
        "{refused:?}"
    );
    let taken = engine(&authority, &statements).submit(&s).await?;
    assert!(matches!(taken, Submitted::Accepted { .. }), "{taken:?}");
    Ok(())
}

#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_member_serves_flight_sql_to_the_clients_it_knows() -> TestResult {
    let now = SystemTime::now();
    let authority = Authority::create("install-test", now)?;
    let server = start(&authority, MEMBER, now).await?;
    // The same member with Flight SQL off: the call has no service there, so the answer comes from the setting.
    let mut trust = authority.member_trust(AdminTrust::Both);
    let (_, enabled) = trust
        .settings
        .iter_mut()
        .find(|(key, _)| key == "krishiv.flightSql.enabled")
        .ok_or("the member trust does not set Flight SQL")?;
    "false".clone_into(enabled);
    let off = start_with(&authority, MEMBER, now, trust).await?;
    // Both are clients the engine knows, so neither answer is a refused caller.
    for role in [ROLE_STATEMENTS, ROLE_MANAGER] {
        let cert = authority.issue_program(role, now)?;
        let path = "/arrow.flight.protocol.FlightService/ListActions";
        let status = status_of(&authority, &cert, server.address, path).await?;
        assert_eq!(status, Some(tonic::Code::Ok), "{role}");
        let status = status_of(&authority, &cert, off.address, path).await?;
        assert_eq!(status, Some(tonic::Code::Unimplemented), "{role}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn serve_s_material_runs_a_statement_on_the_member_it_names_and_no_other() -> TestResult {
    let now = SystemTime::now();
    let authority = Arc::new(Authority::create("install-test", now)?);
    let member = Uuid::new_v4();
    // The member's certificate names it as the start path does (`m-<member uuid>`).
    let server = start(&authority, &server_name(MemberId(member)), now).await?;
    let certificate = Arc::new(StatementsCertificate::new(Arc::clone(&authority), now)?);
    // `serve`'s engine: the program certificate under the install root, the member's name from the target.
    let engine = ConnectEngine::new(tls_source(certificate), Duration::from_secs(1));
    let mut s = submission(&server, "");
    s.target.member_id = member;
    s.text = format!(
        "SELECT assert_true(current_user() = '{}')",
        s.target.principal
    );
    assert_eq!(
        engine.submit(&s).await?,
        Submitted::Accepted {
            engine_handle: None
        }
    );
    let end = engine.progress(&s.target, LONG).await?;
    assert!(matches!(end, Progress::Succeeded { .. }), "{end:?}");
    // The same address under another member's id: the server's certificate does not name it, no call is answered.
    let mut other = submission(&server, "SELECT 1");
    other.target.member_id = Uuid::new_v4();
    let refused = engine.submit(&other).await;
    // The name check, not another TLS failure: the client tells them apart by rustls's text, so a rustls bump that
    // rewords it fails this opt-in test for the wrong reason: update the client then.
    assert!(
        refused
            .as_ref()
            .is_err_and(|e| e.0.as_str().contains(CERTIFICATE_NAME)),
        "not the name check's refusal: {refused:?}"
    );
    // The member is still up: its own id still runs a statement after the refusal.
    let mut again = submission(&server, "SELECT 1");
    again.target.member_id = member;
    assert_eq!(
        engine.submit(&again).await?,
        Submitted::Accepted {
            engine_handle: None
        }
    );
    Ok(())
}

/// Runs `text` in the session of `target` to its end.
async fn run(engine: &ConnectEngine, target: &Target, text: &str) -> TestResult {
    let mut target = target.clone();
    target.operation_id = Uuid::new_v4();
    let submission = Submission {
        target,
        text: text.to_owned(),
        catalog: None,
        schema: None,
        parameters: Default::default(),
        trace: None,
    };
    let answer = engine.submit(&submission).await?;
    if !matches!(answer, Submitted::Accepted { .. }) {
        return Err(format!("{text}: {answer:?}").into());
    }
    let end = engine.progress(&submission.target, LONG).await?;
    if matches!(end, Progress::Succeeded { .. }) {
        Ok(())
    } else {
        Err(format!("{text}: {end:?}").into())
    }
}

/// A renewal while a member runs (HQ1-2c): the member not yet rewritten takes the renewed program leaf; after its
/// files are rewritten and it gets `SIGHUP`, as the compute pass and the `local` backend do, it serves the renewed
/// chain, its open session goes on and it still takes a leaf issued before the renewal.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_running_member_takes_renewed_certificates_and_keeps_its_session() -> TestResult {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject as _;
    let now = SystemTime::now();
    let keys = std::env::temp_dir().join(format!("krishiv-real-renewal-{}", Uuid::new_v4()));
    let made = now - ISSUER_LIFE + Duration::from_secs(10 * 24 * 3600);
    let (old, _) = Authority::load_or_create(&keys, "install-test", made)?;
    let server = start(&old, MEMBER, now).await?;
    let old_leaf = old.issue_program(ROLE_STATEMENTS, now)?;
    let open = engine(&old, &old_leaf);
    let session = submission(&server, "").target;
    run(&open, &session, "SELECT 'before the renewal' AS mark").await?;

    let (renewed, did) =
        Authority::renew(&keys, "install-test", &old.root_sha256()?, now, LOCK_WAIT)?;
    std::fs::remove_dir_all(&keys)?;
    assert!(did.is_some());
    let new_leaf = renewed.issue_program(ROLE_STATEMENTS, now)?;
    let (refused, before) = handshake(&old, &new_leaf, server.address)?;
    assert_eq!(refused, None, "the old anchor takes the new leaf");

    let member = renewed.issue_member_server(
        MEMBER,
        &krishiv_platform_identity::authority::ListenerNames::default(),
        now,
    )?;
    let replace = |name: &str, text: &str| -> std::io::Result<()> {
        // A rename, as the backend does it; the mode is set before the key is in the file.
        let temp = server.dir.join(format!("{name}.new"));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?
            .write_all(text.as_bytes())?;
        std::fs::rename(&temp, server.dir.join(name))
    };
    replace("member.pem", &member.chain_pem)?;
    replace("member.key", &member.key_pem)?;
    replace("client-ca.pem", renewed.program_ca_pem())?;
    let hup = Command::new("kill")
        .args(["-HUP", &server.child.id().to_string()])
        .status()?;
    assert!(hup.success());

    let chain: Vec<Vec<u8>> = CertificateDer::pem_slice_iter(member.chain_pem.as_bytes())
        .map(|der| der.map(|der| der.to_vec()))
        .collect::<Result<_, _>>()?;
    assert_ne!(before, chain);
    let mut shown = before;
    for _ in 0..100 {
        shown = handshake(&old, &new_leaf, server.address)?.1;
        if shown == chain {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(shown == chain, "the member serves the renewed chain");
    assert_eq!(handshake(&old, &old_leaf, server.address)?.0, None);
    // A read-only session keeps no view to find again. The engine gives each session it makes an id of its own, and
    // `system.queries` shows a person all of theirs, the running one too: one id means it is still the first session.
    let one_session = "SELECT assert_true(count(DISTINCT session_id) = 1 \
         AND count_if(query_text = 'SELECT \\'before the renewal\\' AS mark') = 1) FROM system.queries";
    run(&open, &session, one_session).await?;
    run(&engine(&renewed, &new_leaf), &session, one_session).await?;
    // The check can fail: the same person's second session has another id.
    let mut second = session.clone();
    second.session_id = Uuid::new_v4();
    let seen = run(&engine(&renewed, &new_leaf), &second, one_session).await;
    assert!(
        seen.as_ref()
            .is_err_and(|e| e.to_string().contains("USER_RAISED_EXCEPTION")),
        "a second session is not told from the first: {seen:?}"
    );
    Ok(())
}
