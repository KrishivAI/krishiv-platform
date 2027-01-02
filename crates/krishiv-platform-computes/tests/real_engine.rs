// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`ConnectEngine`] against a real `krishiv server`: mutual TLS, act-as, and the engine's own answers. Ignored by
//! default; nightly's `real-engine` job runs it. By hand, run it with the `openssl` command on the path and
//! `KRISHIV_PLATFORM_TEST_ENGINE=<krishiv binary> cargo nextest run --run-ignored only -E 'binary(real_engine)'`.

use std::error::Error;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_computes::backend::MemberId;
use krishiv_platform_computes::local::{AdminProbe, Identity, ReadyProbe, server_name};
use krishiv_platform_computes::resource_groups::{document, in_force};
use krishiv_platform_computes::settings::{Limits, Profile};
use krishiv_platform_computes::statement_api::{
    CONSOLE_PAGE, CancelAnswer, ConnectEngine, EngineFailure, NOT_BY_NAME, PageRead, Progress,
    READ_ONLY, STATEMENT_GROUPS, StatementEngine, Submission, Submitted, Target, WRITE_GROUPS,
};
use krishiv_platform_engine_client::admin::{AdminClient, GROUPS_READ_ONLY, PRECONDITION_FAILED};
use krishiv_platform_engine_client::client::CallError;
use krishiv_platform_engine_client::{ParamType, ParamValue, Parameters, SessionMode, TlsMaterial};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The server and its directory; both end with the test.
struct Server {
    child: Child,
    dir: PathBuf,
    address: SocketAddr,
    admin: SocketAddr,
    /// The statements' caller.
    tls: TlsMaterial,
    /// The caller that may change the member.
    manager: TlsMaterial,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn openssl(dir: &Path, args: &[&str]) -> TestResult {
    let out = Command::new("openssl")
        .current_dir(dir)
        .args(args)
        .output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned().into())
    }
}

/// `<name>.pem` and `<name>.key`, signed by `ca`.
fn leaf(dir: &Path, name: &str, san: &str) -> TestResult {
    let (key, csr, pem, ext) = (
        format!("{name}.key"),
        format!("{name}.csr"),
        format!("{name}.pem"),
        format!("{name}.ext"),
    );
    let subject = format!("/CN={name}");
    std::fs::write(
        dir.join(&ext),
        format!("subjectAltName={san}\nextendedKeyUsage=serverAuth,clientAuth\n"),
    )?;
    openssl(
        dir,
        &[
            "req",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-keyout",
            &key,
            "-out",
            &csr,
            "-subj",
            &subject,
        ],
    )?;
    openssl(
        dir,
        &[
            "x509",
            "-req",
            "-in",
            &csr,
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-days",
            "1",
            "-extfile",
            &ext,
            "-out",
            &pem,
        ],
    )
}

/// The workspace's managed folder of `dir`, the server's only allowed local root (as `catalog_settings` sets it).
fn lake(dir: &Path) -> PathBuf {
    dir.join("lake")
}

/// A server with two callers, both admins as `Authority::member_trust` makes the program: the certificate
/// `spiffe://test/platform`, which may act for the reading and the writing group, and `spiffe://test/manager`, which
/// may act for nobody.
async fn start() -> Result<(Server, ConnectEngine), Box<dyn Error>> {
    start_with(None).await
}

/// The server's resource-group file in `dir`.
fn group_file(dir: &Path) -> PathBuf {
    dir.join("groups.json")
}

/// [`start`] with `groups` as the server's resource-group file.
async fn start_with(
    groups: Option<&serde_json::Value>,
) -> Result<(Server, ConnectEngine), Box<dyn Error>> {
    start_named(groups, "member.test", None).await
}

/// [`start_with`] with the server's certificate for `name`, started with `member_id` when given (CM-E1).
async fn start_named(
    groups: Option<&serde_json::Value>,
    host: &str,
    member_id: Option<Uuid>,
) -> Result<(Server, ConnectEngine), Box<dyn Error>> {
    let binary = std::env::var("KRISHIV_PLATFORM_TEST_ENGINE")?;
    let dir = std::env::temp_dir().join(format!("krishiv-real-engine-{}", Uuid::now_v7()));
    std::fs::create_dir(&dir)?;
    std::fs::create_dir(lake(&dir))?;
    openssl(
        &dir,
        &[
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-keyout",
            "ca.key",
            "-out",
            "ca.pem",
            "-subj",
            "/CN=test ca",
            "-days",
            "1",
        ],
    )?;
    leaf(&dir, "member", &format!("DNS:{host}"))?;
    leaf(&dir, "platform", "URI:spiffe://test/platform")?;
    leaf(&dir, "manager", "URI:spiffe://test/manager")?;
    let free = || TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr());
    let (connect, admin) = (free()?, free()?);
    let principal = "krishiv.auth.principals.spiffe://test/platform";
    let (reads, writes) = (STATEMENT_GROUPS[0], WRITE_GROUPS[0]);
    let path = |f: &str| dir.join(f).display().to_string();
    let log = std::fs::File::create(dir.join("log"))?;
    let mut command = Command::new(binary);
    command
        .arg("server")
        .args(["--host", "127.0.0.1"])
        .args(["--port", &admin.port().to_string()])
        .args(["--connect-port", &connect.port().to_string()]);
    for conf in [
        format!("krishiv.server.tls.certFile={}", path("member.pem")),
        format!("krishiv.server.tls.keyFile={}", path("member.key")),
        "krishiv.auth.clientCertificates=required".to_owned(),
        format!("krishiv.auth.clientCa=file:{}", path("ca.pem")),
        // As `Authority::member_trust` sets them, and the manager beside the program.
        "krishiv.auth.roles.admin=spiffe://test/platform,spiffe://test/manager".to_owned(),
        format!("{principal}.privileges=impersonate"),
        format!("{principal}.impersonates=group:{reads},group:{writes}"),
        format!("krishiv.auth.impersonation.roles.operator={reads}"),
        format!("krishiv.auth.impersonation.roles.admin={writes}"),
        format!("krishiv.io.local.allowedRoots={}", lake(&dir).display()),
        // As `catalog_settings` sets it.
        "spark.sql.variable.substitute=false".to_owned(),
    ] {
        command.args(["--conf", &conf]);
    }
    if let Some(id) = member_id {
        command
            .arg("--conf")
            .arg(format!("krishiv.server.memberId={id}"));
    }
    if let Some(groups) = groups {
        let file = group_file(&dir);
        std::fs::write(&file, groups.to_string())?;
        command.arg("--conf").arg(format!(
            "krishiv.workload.resourceGroups.file={}",
            file.display()
        ));
    }
    let read = |f: &str| std::fs::read_to_string(dir.join(f));
    let of = |name: &str| -> std::io::Result<TlsMaterial> {
        Ok(TlsMaterial {
            ca_pem: read("ca.pem")?,
            cert_pem: read(&format!("{name}.pem"))?,
            key_pem: read(&format!("{name}.key"))?.into(),
            domain: host.to_owned(),
        })
    };
    let (tls, manager) = (of("platform")?, of("manager")?);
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
        tls: tls.clone(),
        manager,
    };
    for _ in 0..300 {
        if std::net::TcpStream::connect(connect).is_ok() {
            let engine =
                ConnectEngine::new(Arc::new(move |_| Ok(tls.clone())), Duration::from_secs(1));
            return Ok((server, engine));
        }
        if server.child.try_wait()?.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let log = std::fs::read_to_string(server.dir.join("log"))?;
    Err(format!("the server did not listen: {log}").into())
}

fn submission(server: &Server, text: &str) -> Submission {
    Submission {
        target: Target {
            member_id: Uuid::now_v7(),
            address: server.address.to_string(),
            principal: Uuid::now_v7(),
            session_id: Uuid::now_v7(),
            operation_id: Uuid::now_v7(),
            mode: SessionMode::Read,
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

/// [`submission`] in a session of `mode`.
fn submission_in(server: &Server, mode: SessionMode, text: &str) -> Submission {
    let mut s = submission(server, text);
    s.target.mode = mode;
    s
}

/// The class of a statement `mode`'s session refuses.
const fn refusal(mode: SessionMode) -> &'static str {
    match mode {
        SessionMode::Read => READ_ONLY,
        SessionMode::Write => NOT_BY_NAME,
        // No class: the engine refuses nothing by mode in a load's session, and no text goes into one.
        SessionMode::Load(_) => "no refusal",
    }
}

const ACCEPTED: Submitted = Submitted::Accepted {
    engine_handle: None,
};
const LONG: Duration = Duration::from_secs(20);

/// What the readiness probe reads from `server` once it is ready.
async fn probed(
    probe: &AdminProbe,
    server: &Server,
    member: MemberId,
) -> Result<Identity, Box<dyn Error>> {
    for _ in 0..300 {
        if let Some(identity) = probe.probe(server.admin, member).await {
            return Ok(identity);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let log = std::fs::read_to_string(server.dir.join("log"))?;
    Err(format!("the server was never ready: {log}").into())
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn a_member_is_known_with_and_without_the_member_id_setting() -> TestResult {
    let member = MemberId(Uuid::now_v7());
    let probe_of = |server: &Server| {
        let tls = server.tls.clone();
        AdminProbe::new(Arc::new(move |_| {
            let tls = tls.clone();
            Box::pin(async move { Some(tls) })
        }))
    };
    let known = Identity {
        member: Some(member),
    };

    // Started with no id: an engine that reports ids answers an empty one.
    let (server, _engine) = start_named(None, &server_name(member), None).await?;
    let probe = probe_of(&server).with_unnamed_members();
    assert_eq!(probed(&probe, &server, member).await?, known);
    drop(server);

    // Started with its id, the report itself names it.
    let (server, _engine) = start_named(None, &server_name(member), Some(member.0)).await?;
    assert_eq!(probed(&probe_of(&server), &server, member).await?, known);
    Ok(())
}

#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn statements_run_as_their_owner_over_mutual_tls() -> TestResult {
    let (server, engine) = start().await?;

    // A statement runs, a repeat attaches, another text under its id is refused, and the session is its owner's alone.
    let s = submission(&server, "SELECT current_user()");
    assert_eq!(engine.submit(&s).await?, ACCEPTED);
    let end = engine.progress(&s.target, LONG).await?;
    assert!(matches!(end, Progress::Succeeded { .. }), "{end:?}");
    assert_eq!(engine.submit(&s).await?, ACCEPTED, "the same plan attaches");
    let changed = Submission {
        text: "SELECT 2".to_owned(),
        ..s.clone()
    };
    assert_eq!(engine.submit(&changed).await?, Submitted::Known);
    let other = Target {
        principal: Uuid::now_v7(),
        ..s.target.clone()
    };
    let seen = engine.progress(&other, Duration::ZERO).await;
    assert!(
        !matches!(seen, Ok(Progress::Succeeded { .. } | Progress::Running)),
        "another principal sees the owner's operation: {seen:?}"
    );

    // An error's position is in UTF-8 bytes: `é` is one character, two bytes.
    let s = submission(&server, "SELECT 'é', 1/0");
    let failure = match engine.submit(&s).await? {
        Submitted::Refused(f) => f,
        _ => match engine.progress(&s.target, LONG).await? {
            Progress::Failed(f) => f,
            p => return Err(format!("expected a failure, got {p:?}").into()),
        },
    };
    assert_eq!(failure.class, "DIVIDE_BY_ZERO");
    assert_eq!((failure.start, failure.stop), (Some(13), Some(15)));

    // A running statement is cancelled. The join runs for seconds, so the cancel comes before its end; a server
    // that answered a submit only after the run would end it first.
    let s = submission(
        &server,
        "SELECT count(*) FROM range(0, 4000000) a JOIN range(0, 4000000) b ON a.id + b.id = -1",
    );
    assert_eq!(engine.submit(&s).await?, ACCEPTED);
    let cancelled = engine.cancel(&s.target).await?;
    assert_eq!(cancelled, CancelAnswer::Cancelled);
    let end = engine.progress(&s.target, LONG).await?;
    assert_eq!(end, Progress::Cancelled);
    Ok(())
}

/// How a statement ended, with its first page's rows.
#[derive(Debug)]
enum Outcome {
    Rows(Vec<Vec<serde_json::Value>>),
    Failed(EngineFailure),
}

impl Outcome {
    fn class(&self) -> &str {
        match self {
            Self::Rows(_) => "",
            Self::Failed(f) => &f.class,
        }
    }
}

/// Runs `s` to its end and reads its first page.
async fn run(engine: &ConnectEngine, s: &Submission) -> Result<Outcome, Box<dyn Error>> {
    match engine.submit(s).await? {
        Submitted::Refused(f) => return Ok(Outcome::Failed(f)),
        Submitted::Accepted { .. } => {}
        other => return Err(format!("{}: {other:?}", s.text).into()),
    }
    match engine.progress(&s.target, LONG).await? {
        Progress::Succeeded { .. } => {}
        Progress::Failed(f) => return Ok(Outcome::Failed(f)),
        other => return Err(format!("{}: {other:?}", s.text).into()),
    }
    match engine.page(&s.target, None, None, CONSOLE_PAGE).await? {
        PageRead::Page(page) => Ok(Outcome::Rows(page.rows)),
        other => Err(format!("{}: {other:?}", s.text).into()),
    }
}

/// Writes one row, `marker`, as `format` files in `folder`, with the engine's own command line (no server).
fn write_files(folder: &Path, format: &str, marker: &str) -> TestResult {
    let out = Command::new(std::env::var("KRISHIV_PLATFORM_TEST_ENGINE")?)
        .args(["sql", "-e"])
        .arg(format!(
            "INSERT OVERWRITE DIRECTORY '{}' USING {format} SELECT '{marker}' AS s",
            folder.display()
        ))
        .output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned().into())
    }
}

/// A person who may run on the compute reads no file of the workspace's folder by its path: not a table's they
/// hold no grant on, not another person's, not a volume's, by any route of the SQL text.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn no_statement_reads_the_workspace_s_files_by_path() -> TestResult {
    reads_no_file_by_path(SessionMode::Read).await
}

/// The same of a session that may write.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn no_statement_reads_the_workspace_s_files_by_path_in_a_session_that_writes() -> TestResult {
    reads_no_file_by_path(SessionMode::Write).await
}

async fn reads_no_file_by_path(mode: SessionMode) -> TestResult {
    const MARKER: &str = "another-persons-row";
    let (server, engine) = start().await?;
    let lake = lake(&server.dir);
    let formats = ["parquet", "csv", "json", "text"];
    let mut texts = Vec::new();
    for place in ["default/t/0193/data", "users/0193/notes", "default/v/0193"] {
        for format in formats {
            let folder = lake.join(place).join(format);
            std::fs::create_dir_all(&folder)?;
            write_files(&folder, format, MARKER)?;
            texts.push(format!("SELECT * FROM {format}.`{}`", folder.display()));
        }
        let folder = lake.join(place).join("parquet");
        let path = folder.display();
        texts.extend([
            format!("SELECT * FROM parquet.`{path}/*.parquet`"),
            format!("SELECT * FROM parquet.`file://{path}`"),
            format!("SELECT * FROM orc.`{path}`"),
            format!("SELECT * FROM delta.`{path}`"),
            format!("SELECT * FROM iceberg.`{path}`"),
            format!("SELECT * FROM avro.`{path}`"),
            format!("SELECT * FROM binaryFile.`{path}`"),
            format!("SELECT * FROM read_files('{path}')"),
            format!("SELECT * FROM read_parquet('{path}')"),
            format!("WITH f AS (SELECT * FROM parquet.`{path}`) SELECT * FROM f"),
            format!("SELECT (SELECT max(s) FROM parquet.`{path}`)"),
            format!("SELECT 1 WHERE EXISTS (SELECT * FROM parquet.`{path}`)"),
            format!("TABLE parquet.`{path}`"),
            format!("EXECUTE IMMEDIATE 'SELECT * FROM parquet.`{path}`'"),
            format!("BEGIN SELECT * FROM parquet.`{path}`; END"),
            format!("EXPLAIN SELECT * FROM parquet.`{path}`"),
            format!("EXPLAIN ANALYZE SELECT * FROM parquet.`{path}`"),
            format!("DESCRIBE QUERY SELECT * FROM parquet.`{path}`"),
            format!("DESCRIBE TABLE parquet.`{path}`"),
            format!("SHOW COLUMNS IN parquet.`{path}`"),
            format!("SHOW CREATE TABLE parquet.`{path}`"),
            format!("SHOW PARTITIONS parquet.`{path}`"),
            format!("ANALYZE TABLE parquet.`{path}` COMPUTE STATISTICS"),
            format!("CACHE TABLE c AS SELECT * FROM parquet.`{path}`"),
            format!("CREATE TEMPORARY VIEW v USING parquet OPTIONS (path '{path}')"),
            format!("CREATE TEMPORARY VIEW v AS SELECT * FROM parquet.`{path}`"),
            format!("CREATE TABLE c USING parquet LOCATION '{path}'"),
            format!("CREATE TABLE c USING parquet OPTIONS (path '{path}')"),
            format!("CREATE TABLE c USING parquet AS SELECT * FROM parquet.`{path}`"),
            format!("INSERT OVERWRITE DIRECTORY '{path}/out' USING parquet SELECT 1 AS x"),
            format!("LOAD DATA INPATH '{path}' INTO TABLE c"),
            format!("REFRESH '{path}'"),
            format!("ADD FILE '{path}'"),
        ]);
    }
    let mut passed = Vec::new();
    for text in &texts {
        let outcome = run(&engine, &submission_in(&server, mode, text)).await?;
        eprintln!("{:<34} {text}", outcome.class());
        // `EXPLAIN` answers with its failure as a row, the same for any path.
        let explained = matches!(&outcome, Outcome::Rows(rows) if text.starts_with("EXPLAIN SELECT")
            && rows.len() == 1 && format!("{rows:?}").contains("Error occurred during query planning"));
        if matches!(outcome, Outcome::Rows(_)) && !explained {
            passed.push(format!("{text}: {outcome:?}"));
        }
    }
    assert!(passed.is_empty(), "ran: {passed:#?}");
    // The refusal is the platform's: a class a program reads and a sentence that says why, with no path in it.
    for format in formats {
        let folder = lake.join("default/t/0193/data").join(format);
        let text = format!("SELECT * FROM {format}.`{}`", folder.display());
        let Outcome::Failed(f) = run(&engine, &submission_in(&server, mode, &text)).await? else {
            return Err(format!("{text} ran").into());
        };
        assert_eq!(f.class, refusal(mode), "{text}: {f:?} {}", f.message);
        assert!(f.message.contains("file path"), "{}", f.message);
        assert!(!f.message.contains("lake"), "{}", f.message);
    }
    // Whether a path exists is not told apart either.
    let gone = submission_in(
        &server,
        mode,
        &format!("SELECT * FROM parquet.`{}/gone`", lake.display()),
    );
    assert_eq!(run(&engine, &gone).await?.class(), refusal(mode));
    let mut explained = Vec::new();
    for path in [lake.join("default/t/0193/data/parquet"), lake.join("gone")] {
        let text = format!("EXPLAIN SELECT * FROM parquet.`{}`", path.display());
        explained.push(format!(
            "{:?}",
            run(&engine, &submission_in(&server, mode, &text)).await?
        ));
    }
    assert_eq!(explained[0], explained[1]);
    Ok(())
}

/// Where the workspace's files are is not told: `SET` is refused, and no system table prints the setting.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn no_statement_prints_the_allowed_roots() -> TestResult {
    prints_no_allowed_root(SessionMode::Read).await
}

/// The same of a session that may write.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn no_statement_prints_the_allowed_roots_in_a_session_that_writes() -> TestResult {
    prints_no_allowed_root(SessionMode::Write).await
}

async fn prints_no_allowed_root(mode: SessionMode) -> TestResult {
    let (server, engine) = start().await?;
    let lake = lake(&server.dir).display().to_string();
    for text in [
        "SET",
        "SET -v",
        "SET krishiv.io.local.allowedRoots",
        "SELECT * FROM system.catalogs",
        "SELECT * FROM system.capabilities",
        "SHOW CATALOGS",
        "DESCRIBE NAMESPACE EXTENDED default",
        "SELECT '${krishiv.io.local.allowedRoots}'",
        "SELECT '${spark:krishiv.io.local.allowedRoots}'",
    ] {
        let seen = match run(&engine, &submission_in(&server, mode, text)).await? {
            Outcome::Rows(rows) => format!("{rows:?}"),
            Outcome::Failed(f) => format!("{f:?} {}", f.message),
        };
        eprintln!("{text}: {seen:.300}");
        assert!(!seen.contains(&lake), "{text} prints the folder: {seen}");
    }
    Ok(())
}

/// The grants of a workspace are the platform's, not the engine's: no statement changes or lists them.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn no_statement_changes_a_grant() -> TestResult {
    let (server, engine) = start().await?;
    for (text, class) in [
        ("GRANT SELECT ON SCHEMA default TO user:asha", READ_ONLY),
        ("REVOKE SELECT ON SCHEMA default FROM user:asha", READ_ONLY),
    ] {
        let outcome = run(&engine, &submission(&server, text)).await?;
        assert_eq!(outcome.class(), class, "{text}: {outcome:?}");
    }
    let shown = run(
        &engine,
        &submission(&server, "SHOW GRANTS ON SCHEMA default"),
    )
    .await?;
    eprintln!("SHOW GRANTS: {shown:?}");
    assert!(
        !matches!(&shown, Outcome::Rows(rows) if !rows.is_empty()),
        "{shown:?}"
    );
    Ok(())
}

/// On one compute, a person finds nothing of another's statements in any system table, and still finds
/// their own.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn the_system_tables_show_a_person_their_own_rows_only() -> TestResult {
    system_tables_show_own_rows_only(SessionMode::Read).await
}

/// The same of a session that may write.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn the_system_tables_show_a_person_their_own_rows_only_in_a_session_that_writes() -> TestResult
{
    system_tables_show_own_rows_only(SessionMode::Write).await
}

async fn system_tables_show_own_rows_only(mode: SessionMode) -> TestResult {
    let (server, engine) = start().await?;
    let first = submission_in(&server, mode, "SELECT 'first-persons-text' AS s");
    assert!(matches!(run(&engine, &first).await?, Outcome::Rows(_)));
    let failed = Submission {
        target: Target {
            session_id: Uuid::now_v7(),
            operation_id: Uuid::now_v7(),
            ..first.target.clone()
        },
        text: "SELECT 'first-persons-text', 1/0".to_owned(),
        ..first.clone()
    };
    assert!(matches!(run(&engine, &failed).await?, Outcome::Failed(_)));
    // Still running while the second person looks.
    let running = Submission {
        target: Target {
            session_id: Uuid::now_v7(),
            operation_id: Uuid::now_v7(),
            ..first.target.clone()
        },
        text: "SELECT count(*), 'first-persons-text' FROM range(0, 4000000) a \
               JOIN range(0, 4000000) b ON a.id + b.id = -1"
            .to_owned(),
        ..first.clone()
    };
    assert_eq!(engine.submit(&running).await?, ACCEPTED);

    let second = Uuid::now_v7();
    let secrets = [
        "first-persons-text".to_owned(),
        first.target.principal.to_string(),
        first.target.session_id.to_string(),
        running.target.session_id.to_string(),
        // The query ids, last.
        first.target.operation_id.to_string(),
        running.target.operation_id.to_string(),
    ];
    let ask = |principal: Uuid, text: String| {
        let mut s = submission_in(&server, mode, &text);
        s.target.principal = principal;
        s
    };
    let mut leaks = Vec::new();
    for table in [
        "capabilities",
        "caches",
        "catalogs",
        "memory",
        "metrics",
        "operators",
        "partition_advice",
        "queries",
        "resource_groups",
        "sessions",
    ] {
        let outcome = run(
            &engine,
            &ask(second, format!("SELECT * FROM system.{table}")),
        )
        .await?;
        let seen = match &outcome {
            Outcome::Rows(rows) => format!("{rows:?}"),
            Outcome::Failed(f) => format!("{} {}", f.class, f.message),
        };
        // The engine names the memory pool of each running query after its id, for everyone: an id is no right (the
        // owner is checked on every call), and the text, the person and the session stay out of it.
        let named = match table {
            "memory" => &secrets[..4],
            _ => &secrets[..],
        };
        if named.iter().any(|s| seen.contains(s.as_str())) {
            leaks.push(format!("system.{table}: {seen}"));
        }
    }
    assert!(leaks.is_empty(), "{leaks:#?}");
    // The check can fail: the first person finds their own statement.
    let own = ask(
        first.target.principal,
        "SELECT query_text FROM system.queries WHERE query_text LIKE '%first-persons-text%'"
            .to_owned(),
    );
    let Outcome::Rows(rows) = run(&engine, &own).await? else {
        return Err("a person's own rows were refused".into());
    };
    assert!(rows.len() >= 2, "{rows:?}");
    assert_eq!(
        engine.cancel(&running.target).await?,
        CancelAnswer::Cancelled
    );
    Ok(())
}

/// What an agent may run over `run_query`: a query answers; whatever would change the data, the catalog or the
/// session is refused by the session itself, before it does anything.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn a_read_only_session_answers_queries_and_changes_nothing() -> TestResult {
    let (server, engine) = start().await?;
    let answer = run(&engine, &submission(&server, "SELECT 1 + 1 AS two")).await?;
    assert!(
        matches!(&answer, Outcome::Rows(rows) if rows.len() == 1),
        "{answer:?}"
    );
    let tables = |outcome: &Outcome| format!("{outcome:?}");
    let before = tables(&run(&engine, &submission(&server, "SHOW TABLES")).await?);
    for text in [
        "CREATE TABLE agent_t (x INT) USING parquet",
        "CREATE TABLE agent_t USING parquet AS SELECT 1 AS x",
        "CREATE OR REPLACE VIEW agent_v AS SELECT 1 AS x",
        "CREATE TEMPORARY VIEW agent_v AS SELECT 1 AS x",
        "CREATE SCHEMA agent_s",
        "INSERT INTO agent_t VALUES (1)",
        "DROP TABLE IF EXISTS agent_t",
        "DROP SCHEMA IF EXISTS agent_s",
        "SET spark.sql.ansi.enabled=false",
        "SET krishiv.io.local.allowedRoots=/",
        "EXECUTE IMMEDIATE 'CREATE SCHEMA agent_s'",
    ] {
        let outcome = run(&engine, &submission(&server, text)).await?;
        eprintln!("{:<34} {text}", outcome.class());
        assert_eq!(outcome.class(), READ_ONLY, "{text}: {outcome:?}");
    }
    let after = tables(&run(&engine, &submission(&server, "SHOW TABLES")).await?);
    assert_eq!(after, before);
    let schemas = run(&engine, &submission(&server, "SHOW SCHEMAS")).await?;
    assert!(!tables(&schemas).contains("agent_s"), "{schemas:?}");
    Ok(())
}

/// The class of a refused admin call.
fn admin_refusal<T: std::fmt::Debug>(
    answer: Result<T, CallError>,
) -> Result<String, Box<dyn Error>> {
    match answer {
        Err(CallError::Engine(e)) => Ok(e.class.unwrap_or_default()),
        other => Err(format!("expected a refusal, got {other:?}").into()),
    }
}

/// The compute's limits reach a running member: the engine takes the document of each profile, a replace holds the
/// sessions already open, and the file keeps it for a restart.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn a_replaced_group_document_limits_the_sessions_already_open() -> TestResult {
    let seed = document(Profile::Sql, &Limits::default());
    let (server, engine) = start_with(Some(&seed)).await?;
    let admin = AdminClient::connect_lazy(&server.admin.to_string(), Some(&server.manager))?;
    let held = admin.resource_groups().await?;
    assert!(in_force(&held.document, &seed), "{held:?}");

    // The statements' certificate reads the groups and may replace them: `Authority::member_trust` makes it admin.
    let statements = AdminClient::connect_lazy(&server.admin.to_string(), Some(&server.tls))?;
    let read = statements.resource_groups().await?;
    assert_eq!(read.etag, held.etag, "{read:?}");
    statements
        .replace_resource_groups(&seed.to_string(), &held.etag, "statements")
        .await?;
    let held = admin.resource_groups().await?;
    assert!(in_force(&held.document, &seed), "{held:?}");
    // And the manager's acts for nobody.
    let manager = server.manager.clone();
    let as_manager = ConnectEngine::new(
        Arc::new(move |_| Ok(manager.clone())),
        Duration::from_secs(1),
    );
    // The engine's own refusal; a transport error or another failure fails the test.
    let acted = run(&as_manager, &submission(&server, "SELECT 1")).await?;
    let Outcome::Failed(refused) = acted else {
        return Err(format!("the manager acted for a caller: {acted:?}").into());
    };
    assert_eq!(
        refused.class, "KRISHIV_AUTH_IMPERSONATION_DENIED",
        "{refused:?}"
    );

    // Without limits two statements run at once.
    let long =
        "SELECT count(*) FROM range(0, 4000000) a JOIN range(0, 4000000) b ON a.id + b.id = -1";
    let open = submission(&server, "SELECT 1");
    assert!(matches!(run(&engine, &open).await?, Outcome::Rows(_)));
    let busy = submission(&server, long);
    assert_eq!(engine.submit(&busy).await?, ACCEPTED);
    let again = |text: &str| {
        let mut next = open.clone();
        next.target.operation_id = Uuid::now_v7();
        next.text = text.to_owned();
        next
    };
    assert!(matches!(
        run(&engine, &again("SELECT 2")).await?,
        Outcome::Rows(_)
    ));

    // One slot and no queue: the open session's next statement is refused while the other runs.
    let one = Limits {
        concurrency: Some(1),
        max_queued: Some(0),
        ..Limits::default()
    };
    let wanted = document(Profile::Sql, &one);
    let etag = admin
        .replace_resource_groups(&wanted.to_string(), &held.etag, "one")
        .await?;
    let refused = run(&engine, &again("SELECT 3")).await?;
    assert_eq!(
        refused.class(),
        "KRISHIV_RESOURCE_GROUP_QUEUE_FULL",
        "{refused:?}"
    );
    assert_eq!(engine.cancel(&busy.target).await?, CancelAnswer::Cancelled);
    assert_eq!(
        engine.progress(&busy.target, LONG).await?,
        Progress::Cancelled
    );

    // The replace is in the file, and the etag before it is refused.
    let now = admin.resource_groups().await?;
    assert!(in_force(&now.document, &wanted), "{now:?}");
    assert_eq!((&now.etag, &now.file_etag), (&etag, &etag));
    let file = std::fs::read_to_string(group_file(&server.dir))?;
    assert!(in_force(&file, &wanted), "{file}");
    let stale = admin
        .replace_resource_groups(&seed.to_string(), &held.etag, "stale")
        .await;
    assert_eq!(admin_refusal(stale)?, PRECONDITION_FAILED);

    // A limit on a query's memory holds in the leaf the query runs in.
    let memory = Limits {
        memory_per_query_bytes: Some(1 << 20),
        ..Limits::default()
    };
    let sorted = "SELECT max(s) FROM (SELECT collect_list(id) AS s FROM range(0, 4000000))";
    let before = run(&engine, &submission(&server, sorted)).await?;
    assert!(matches!(before, Outcome::Rows(_)), "{before:?}");
    let mut etag = etag;
    for profile in Profile::ALL {
        let wanted = document(profile, &memory);
        etag = admin
            .replace_resource_groups(&wanted.to_string(), &etag, profile.as_str())
            .await?;
        let over = run(&engine, &submission(&server, sorted)).await?;
        assert!(over.class().contains("MEMORY"), "{profile:?}: {over:?}");
    }
    Ok(())
}

/// A member started without a group file takes no limits: every backend has to give it one.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn a_member_without_a_group_file_refuses_a_replace() -> TestResult {
    let (server, _) = start().await?;
    let admin = AdminClient::connect_lazy(&server.admin.to_string(), Some(&server.manager))?;
    let held = admin.resource_groups().await?;
    assert_eq!(held.document, "");
    let wanted = document(Profile::Agent, &Limits::default());
    let answer = admin
        .replace_resource_groups(&wanted.to_string(), &held.etag, "none")
        .await;
    assert_eq!(admin_refusal(answer)?, GROUPS_READ_ONLY);
    Ok(())
}

/// What the activity poll of the idle stop sees: a query that runs, also one without a table, is work; an open
/// session that does nothing is not. A result that no one has fetched yet is not seen: the engine reports none (E-k).
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn a_running_query_without_a_table_is_work_and_an_open_session_is_not() -> TestResult {
    let (server, engine) = start().await?;
    let admin = AdminClient::connect_lazy(&server.admin.to_string(), Some(&server.tls))?;
    // The engine lists a query shortly after it took it, and drops it shortly after its end.
    let becomes = async |busy: bool| -> TestResult {
        for _ in 0..100 {
            if admin.busy().await? == busy {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(format!("busy is not {busy}").into())
    };
    assert!(!admin.busy().await?, "a new member");

    let long = submission(
        &server,
        "SELECT count(*) FROM range(0, 4000000) a JOIN range(0, 4000000) b ON a.id + b.id = -1",
    );
    assert_eq!(engine.submit(&long).await?, ACCEPTED);
    becomes(true).await?;
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(admin.busy().await?, "for as long as it runs");
    }
    assert_eq!(
        engine.progress(&long.target, Duration::ZERO).await?,
        Progress::Running
    );
    assert_eq!(engine.cancel(&long.target).await?, CancelAnswer::Cancelled);
    assert_eq!(
        engine.progress(&long.target, LONG).await?,
        Progress::Cancelled
    );
    becomes(false).await
}

/// Parameters reach the engine as values it binds: named and positional, a date, an array; a marker with no value
/// is the engine's own error, and a value is never read as SQL.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn parameters_are_bound_as_values() -> TestResult {
    let (server, engine) = start().await?;
    let named = Submission {
        parameters: Parameters::Named(vec![
            ("n".to_owned(), ParamValue::Int(7)),
            ("d".to_owned(), ParamValue::Date(20_788)),
            (
                "ids".to_owned(),
                ParamValue::Array {
                    element: ParamType::BigInt,
                    values: vec![ParamValue::BigInt(1), ParamValue::BigInt(2)],
                },
            ),
            (
                "s".to_owned(),
                ParamValue::String("x' OR '1'='1".to_owned()),
            ),
        ]),
        ..submission(
            &server,
            "SELECT :n + 1 AS a, CAST(:d AS STRING) AS d, array_contains(:ids, 2) AS c, :s AS s",
        )
    };
    let Outcome::Rows(rows) = run(&engine, &named).await? else {
        return Err("the named statement failed".into());
    };
    let shown = format!("{rows:?}");
    assert_eq!(rows.len(), 1, "{shown}");
    for part in ["8", "2026-12-01", "true", "x' OR '1'='1"] {
        assert!(shown.contains(part), "{part} in {shown}");
    }

    let positional = Submission {
        parameters: Parameters::Positional(vec![
            ParamValue::String("a".to_owned()),
            ParamValue::Null(ParamType::Int),
        ]),
        ..submission(&server, "SELECT ? AS s, ? IS NULL AS n")
    };
    let Outcome::Rows(rows) = run(&engine, &positional).await? else {
        return Err("the positional statement failed".into());
    };
    let shown = format!("{rows:?}");
    assert!(shown.contains("\"a\"") && shown.contains("true"), "{shown}");

    let unbound = submission(&server, "SELECT :missing");
    let outcome = run(&engine, &unbound).await?;
    assert_eq!(outcome.class(), "UNBOUND_SQL_PARAMETER", "{outcome:?}");
    Ok(())
}

/// The session that may write binds them the same way.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and openssl"]
async fn parameters_are_bound_as_values_in_a_session_that_writes() -> TestResult {
    let (server, engine) = start().await?;
    let writing = Submission {
        parameters: Parameters::Positional(vec![ParamValue::String("DROP TABLE t".to_owned())]),
        ..submission_in(&server, SessionMode::Write, "SELECT ? AS s")
    };
    let Outcome::Rows(rows) = run(&engine, &writing).await? else {
        return Err("the statement in a session that may write failed".into());
    };
    let shown = format!("{rows:?}");
    assert!(shown.contains("DROP TABLE t"), "{shown}");

    let unbound = submission_in(&server, SessionMode::Write, "SELECT :missing");
    let outcome = run(&engine, &unbound).await?;
    assert_eq!(outcome.class(), "UNBOUND_SQL_PARAMETER", "{outcome:?}");
    Ok(())
}
