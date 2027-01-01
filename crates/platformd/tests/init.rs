// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd init` end to end against Postgres (the row "`platformd init --print-link`": stdout is exactly one
//! line, the link, for `setup` and `--recover`; a refused run exits non-zero with empty stdout; a second run voids
//! the first link).

use std::error::Error;

use krishiv_platform_store::install::{NEW_COMPUTE_ENGINE, link_hash, new_computes_take_line};
use krishiv_platform_store::program_secret::Replace;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::init::{InitArgs, InitError, LinkOutput, fold_admin, parse_args, run};
use platformd::program_secret::{Admin, admin, parse_admin};
use sqlx::Connection as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CONSOLE: &str = "https://console.example.com";

struct Ran {
    result: Result<(), InitError>,
    stdout: String,
    stderr: String,
}

async fn init(db: &TestDb, words: &[&str]) -> Result<Ran, Box<dyn Error>> {
    let args = parse_args(words.iter().map(|w| (*w).to_owned()))?;
    run_args(db, &args).await
}

async fn run_args(db: &TestDb, args: &InitArgs) -> Result<Ran, Box<dyn Error>> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let result = run(&db.store, args, CONSOLE, &mut stdout, &mut stderr).await;
    Ok(Ran {
        result,
        stdout: String::from_utf8(stdout)?,
        stderr: String::from_utf8(stderr)?,
    })
}

/// The secret of a `--print-link` run's stdout, after checking it is the link and one newline.
fn secret_of(stdout: &str) -> &str {
    let prefix = format!("{CONSOLE}/setup/");
    let line = stdout.strip_suffix('\n').unwrap_or_default();
    assert!(!line.contains('\n'), "more than one line: {stdout:?}");
    let secret = line.strip_prefix(prefix.as_str()).unwrap_or_default();
    assert_eq!(secret.len(), 43, "not a link: {stdout:?}");
    secret
}

async fn redeem(db: &TestDb, secret: &str) -> Result<Option<String>, Box<dyn Error>> {
    let mut app = db.connect(Role::App).await?;
    Ok(sqlx::query_scalar("SELECT setup_link_redeem($1)")
        .bind(link_hash(secret))
        .fetch_one(&mut app)
        .await?)
}

type RecordRow = (Uuid, String, Option<String>, Option<String>, Option<String>);

/// Every `organization.*` record: organization, action, object id, principal id and the `link` detail.
async fn recover_records(db: &TestDb) -> Result<Vec<RecordRow>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    Ok(sqlx::query_as(
        "SELECT org_id, action, object_id, principal_id, concat_ws(' via ', details->>'link', details->>'via') \
         FROM org_audit_records \
         WHERE action LIKE 'organization.%' ORDER BY at",
    )
    .fetch_all(&mut admin)
    .await?)
}

async fn secret_records(db: &TestDb) -> Result<Vec<String>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    Ok(sqlx::query_scalar(
        "SELECT action FROM org_audit_records WHERE action LIKE 'program_secret.%' ORDER BY at",
    )
    .fetch_all(&mut admin)
    .await?)
}

async fn stored_org(db: &TestDb) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = db.store.cross_organization().await?;
    let id: String = sqlx::query_scalar("SELECT value FROM install_settings WHERE key = 'org_id'")
        .fetch_one(&mut *tx)
        .await?;
    Ok(Uuid::parse_str(&id)?)
}

async fn create_org(db: &TestDb, org: Uuid) -> TestResult {
    // The organization's own transaction makes its row (the cross-organization role inserts nothing, XO1-2).
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'Acme', 'acme')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn print_link_prints_the_link_alone_and_a_second_run_voids_the_first() -> TestResult {
    let db = TestDb::new().await?;
    let first = init(&db, &["--print-link"]).await?;
    assert!(first.result.is_ok(), "{:?}", first.result);
    let first_secret = secret_of(&first.stdout).to_owned();
    let org = stored_org(&db).await?;
    assert!(first.stderr.contains(&org.to_string()), "{}", first.stderr);
    assert!(first.stderr.contains("setup link"), "{}", first.stderr);

    let takes_line = async || -> Result<bool, Box<dyn Error>> {
        let mut tx = db.store.cross_organization().await?;
        Ok(new_computes_take_line(&mut tx).await?)
    };
    assert!(
        takes_line().await?,
        "a new install's computes stay on the engine they are made with"
    );
    // As an install made before 0.2 has it: a later `init` does not add the row.
    let mut admin = sqlx::PgConnection::connect_with(&db.admin_options()).await?;
    sqlx::query("DELETE FROM install_settings WHERE key = $1")
        .bind(NEW_COMPUTE_ENGINE)
        .execute(&mut admin)
        .await?;
    admin.close().await?;

    let second = init(&db, &["--print-link"]).await?;
    assert!(second.result.is_ok(), "{:?}", second.result);
    assert!(!takes_line().await?);
    let second_secret = secret_of(&second.stdout);
    assert_ne!(first_secret, second_secret);
    assert_eq!(stored_org(&db).await?, org, "a second run drew another id");

    assert_eq!(
        redeem(&db, &first_secret).await?,
        None,
        "the first link still works"
    );
    assert_eq!(redeem(&db, second_secret).await?.as_deref(), Some("setup"));
    assert_eq!(
        redeem(&db, second_secret).await?,
        None,
        "the link worked twice"
    );
    Ok(())
}

#[tokio::test]
async fn a_plain_run_prints_everything_on_stdout() -> TestResult {
    let db = TestDb::new().await?;
    let ran = init(&db, &["--region", "eu-1", "--cell=c1"]).await?;
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.stderr, "");
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(lines.len(), 5, "{}", ran.stdout);
    assert!(
        lines.contains(&"region: eu-1") && lines.contains(&"cell: c1"),
        "{}",
        ran.stdout
    );
    let link = lines.last().copied().unwrap_or_default();
    assert_eq!(
        redeem(&db, secret_of(&format!("{link}\n")))
            .await?
            .as_deref(),
        Some("setup")
    );
    Ok(())
}

#[tokio::test]
async fn refusals_leave_stdout_empty() -> TestResult {
    let db = TestDb::new().await?;

    // `--recover` before the organization exists.
    let early = init(&db, &["--recover", "--print-link"]).await?;
    assert!(
        matches!(&early.result, Err(InitError::Refused(m)) if m.contains("without `--recover`"))
    );
    assert_eq!((early.stdout.as_str(), early.stderr.as_str()), ("", ""));

    let first = init(&db, &["--print-link", "--region", "eu-1"]).await?;
    assert!(first.result.is_ok(), "{:?}", first.result);

    // Another region than the stored one: refused, and the first link was not voided (the run rolled back).
    let other = init(&db, &["--print-link", "--region", "us-1"]).await?;
    assert!(
        matches!(&other.result, Err(InitError::Refused(m)) if m.contains("eu-1") && m.contains("us-1"))
    );
    assert_eq!(other.stdout, "");

    // Setup once the organization's row exists.
    create_org(&db, stored_org(&db).await?).await?;
    let late = init(&db, &["--print-link"]).await?;
    assert!(matches!(&late.result, Err(InitError::Refused(m)) if m.contains("--recover")));
    assert_eq!(late.stdout, "");
    assert_eq!(
        redeem(&db, secret_of(&first.stdout)).await?.as_deref(),
        Some("setup")
    );
    Ok(())
}

#[tokio::test]
async fn recover_prints_a_recover_link_once_the_organization_exists() -> TestResult {
    let db = TestDb::new().await?;
    let installed = init(&db, &["--no-link"]).await?;
    assert!(installed.result.is_ok(), "{:?}", installed.result);
    let org = stored_org(&db).await?;
    create_org(&db, org).await?;
    let setup = init(&db, &["--print-link"]).await;
    assert!(
        setup.is_ok_and(|r| r.result.is_err()),
        "a setup run once the row exists"
    );
    assert_eq!(recover_records(&db).await?, []);

    let ran = init(&db, &["--recover", "--print-link"]).await?;
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert!(ran.stderr.contains("recover link"), "{}", ran.stderr);
    assert_eq!(
        redeem(&db, secret_of(&ran.stdout)).await?.as_deref(),
        Some("recover")
    );
    assert_eq!(stored_org(&db).await?, org);
    // : `--recover` is recorded, by no principal, in the run's transaction.
    assert_eq!(
        recover_records(&db).await?,
        [(
            org,
            "organization.recover".to_owned(),
            Some(org.to_string()),
            None,
            Some("recover via platformd init".to_owned())
        )]
    );
    Ok(())
}

#[tokio::test]
async fn no_link_writes_the_identity_and_makes_no_link() -> TestResult {
    let db = TestDb::new().await?;
    let first = init(&db, &["--no-link"]).await?;
    assert!(first.result.is_ok(), "{:?}", first.result);
    assert_eq!(first.stdout, "");
    let org = stored_org(&db).await?;
    assert!(
        first.stderr.contains(&format!("organization: {org}")),
        "{}",
        first.stderr
    );
    assert!(first.stderr.contains("region: local"), "{}", first.stderr);

    let mut tx = db.store.cross_organization().await?;
    let links: i64 = sqlx::query_scalar("SELECT count(expires_at) FROM setup_links")
        .fetch_one(&mut *tx)
        .await?;
    drop(tx);
    assert_eq!(links, 0);

    // The install's step 4 then makes the link; the id stays the one `--no-link` drew.
    let link = init(&db, &["--print-link"]).await?;
    assert!(link.result.is_ok(), "{:?}", link.result);
    assert_eq!(stored_org(&db).await?, org);
    // A later `--no-link`, as a re-run of the install would do, keeps the live link.
    let again = init(&db, &["--no-link"]).await?;
    assert!(again.result.is_ok(), "{:?}", again.result);
    assert_eq!(
        redeem(&db, secret_of(&link.stdout)).await?.as_deref(),
        Some("setup")
    );
    Ok(())
}

#[test]
fn arguments() {
    let parse = |w: &[&str]| parse_args(w.iter().map(|w| (*w).to_owned()));
    assert_eq!(
        parse(&[]).ok(),
        Some(InitArgs {
            recover: false,
            output: LinkOutput::Plain,
            region: None,
            cell: None,
            secrets: Vec::new(),
            replace: Replace::Never,
        })
    );
    assert_eq!(
        parse(&["--recover", "--print-link", "--region=eu", "--cell", "c"]).ok(),
        Some(InitArgs {
            recover: true,
            output: LinkOutput::PrintLink,
            region: Some("eu".to_owned()),
            cell: Some("c".to_owned()),
            secrets: Vec::new(),
            replace: Replace::Never,
        })
    );
    assert_eq!(
        parse(&["--no-link"]).ok().map(|a| a.output),
        Some(LinkOutput::NoLink)
    );
    for bad in [
        &["--print-link", "--no-link"][..],
        &["--recover", "--no-link"],
        &["--region"],
        &["--region", "a", "--region", "b"],
        &["--recover=yes"],
        &["--force"],
        &["setup"],
    ] {
        assert!(parse(bad).is_err(), "{bad:?} passed");
    }
}

#[test]
fn admin_init_folds_to_init() {
    let fold = |w: &[&str]| fold_admin(w.iter().map(|w| (*w).to_owned()).collect());
    assert_eq!(fold(&["admin", "init", "--recover"]), ["init", "--recover"]);
    assert_eq!(fold(&["admin", "init"]), ["init"]);
    for kept in [
        &[][..],
        &["admin"],
        &["admin", "serve"],
        &["init", "--no-link"],
        &["init", "admin"],
        &["admin", "admin", "init"],
    ] {
        assert_eq!(fold(kept), kept, "{kept:?} changed");
    }
}

async fn command(db: &TestDb, words: &[&str]) -> Result<String, Box<dyn Error>> {
    let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    let command: Admin = parse_admin(&words)?;
    let mut out = Vec::new();
    admin(&db.store, &command, &mut out).await?;
    Ok(String::from_utf8(out)?)
}

#[tokio::test]
async fn a_program_secret_is_written_rotated_and_removed() -> TestResult {
    let db = TestDb::new().await?;
    let path = std::env::temp_dir().join(format!("secret-{}", Uuid::new_v4()));
    let flag = format!("krishiv-router:default:{}", path.display());
    let base = ["--no-link", "--program-secret", flag.as_str()];

    init(&db, &base).await?.result?;
    let first = std::fs::read_to_string(&path)?;
    let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path)?.permissions());
    assert_eq!(mode & 0o777, 0o440);

    let again = init(&db, &base).await?;
    assert!(
        matches!(again.result, Err(InitError::Refused(_))),
        "{:?}",
        again.result
    );
    assert_eq!(std::fs::read_to_string(&path)?, first);

    let rotate = [&base[..], &["--rotate"]].concat();
    init(&db, &rotate).await?.result?;
    init(&db, &rotate).await?.result?;
    assert_ne!(std::fs::read_to_string(&path)?, first);
    let listed = command(&db, &["list"]).await?;
    assert_eq!(
        listed.matches("krishiv-router:default previous").count(),
        2,
        "{listed}"
    );

    // Before `setup` there is no organization to hold an audit record.
    assert!(secret_records(&db).await?.is_empty());
    create_org(&db, stored_org(&db).await?).await?;
    init(&db, &[&rotate[..], &["--now"]].concat())
        .await?
        .result?;
    let listed = command(&db, &["list"]).await?;
    assert_eq!(listed, "krishiv-router:default current\n");

    command(&db, &["remove", "krishiv-router:default"]).await?;
    assert_eq!(command(&db, &["list"]).await?, "");
    assert!(
        command(&db, &["remove", "krishiv-router:default"])
            .await
            .is_err()
    );
    assert_eq!(
        secret_records(&db).await?,
        ["program_secret.set", "program_secret.remove"]
    );
    std::fs::remove_file(&path)?;
    Ok(())
}

#[tokio::test]
async fn an_unwritable_secret_file_still_shows_the_link_and_writes_the_others() -> TestResult {
    let db = TestDb::new().await?;
    let missing = std::env::temp_dir().join(format!("no-dir-{}/secret", Uuid::new_v4()));
    let path = std::env::temp_dir().join(format!("secret-{}", Uuid::new_v4()));
    let first = format!("krishiv-router:default:{}", missing.display());
    let second = format!("krishiv-collector:default:{}", path.display());

    let ran = init(
        &db,
        &[
            "--print-link",
            "--program-secret",
            &first,
            "--program-secret",
            &second,
        ],
    )
    .await?;
    let error = ran.result.err().ok_or("the run succeeded")?.to_string();
    assert!(error.contains(&missing.display().to_string()), "{error}");
    assert!(!error.contains(&path.display().to_string()), "{error}");
    assert!(!secret_of(&ran.stdout).is_empty());
    assert!(!std::fs::read_to_string(&path)?.is_empty());
    std::fs::remove_file(&path)?;
    Ok(())
}

#[test]
fn program_secret_flags_that_do_not_go_together_are_refused() {
    let one = "krishiv-router:default:/tmp/a";
    let refused: &[&[&str]] = &[
        &["--program-secret", one, "--now"],
        &["--rotate"],
        &["--program-secret", one, "--program-secret", one],
        &[
            "--program-secret",
            one,
            "--program-secret",
            "krishiv-collector:default:/tmp/a",
        ],
    ];
    for words in refused {
        assert!(
            parse_args(words.iter().map(|w| (*w).to_owned())).is_err(),
            "{words:?}"
        );
    }
}

#[tokio::test]
async fn platformd_has_no_program_secret() -> TestResult {
    let words = |w: &[&str]| w.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    for value in ["platformd:default", "krishiv-router:files"] {
        let flag = format!("{value}:/tmp/never");
        let refused = parse_args(words(&["--program-secret", &flag]));
        assert!(refused.is_err_and(|e| e.to_string().contains("program_secret_refused")));
        assert!(parse_admin(&words(&["remove", value])).is_err());
    }
    Ok(())
}
