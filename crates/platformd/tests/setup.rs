// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `platformd setup --open | --print`, the single-binary form's `krishiv setup`: the binary's one line and exit
//! code against a real store, with a stand-in `xdg-open` that records its argument and a stand-in ops listener
//! that answers `/readyz`. Linux only: on macOS the opener is `open`, which this `PATH` resolves to the real
//! `/usr/bin/open`, and the opener gets no process group of its own there (Fable d47205d7b nit 1).
#![cfg(target_os = "linux")]

use std::error::Error;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::config::DATABASE_URL_FILE;
use platformd::serve::{
    APP_URL_FILE, HOUSEKEEPING_URL_FILE, LISTEN_OPS, POSITION_URL_FILE, XORG_URL_FILE,
};
use platformd::setup::{ALREADY_DONE, FAILED, NO_BROWSER, OPENED};
use sqlx::Connection as _;

type TestResult = Result<(), Box<dyn Error>>;
/// Environment variables for the child.
type Env = Vec<(&'static str, String)>;

/// The password the testkit gives every role (test clusters only).
const TEST_PASSWORD: &str = "krishiv-platform-test";

struct Out {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

/// `platformd setup <args>` with only `env` set (and a `PATH` for the stand-in's shell).
fn run(args: &[&str], env: &[(&str, String)]) -> Result<Out, Box<dyn Error>> {
    let out = Command::new(env!("CARGO_BIN_EXE_platformd"))
        .arg("setup")
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .output()?;
    Ok(Out {
        stdout: String::from_utf8(out.stdout)?,
        stderr: String::from_utf8(out.stderr)?,
        code: out.status.code(),
    })
}

#[test]
fn usage_errors_and_an_unreadable_setup() -> TestResult {
    for bad in [&[][..], &["--json"], &["--open", "--print"]] {
        let out = run(bad, &[])?;
        assert_eq!(out.code, Some(2), "{bad:?}: {}", out.stderr);
        assert!(out.stdout.is_empty());
        assert!(
            out.stderr.contains("usage: krishiv setup --open | --print"),
            "{}",
            out.stderr
        );
    }
    // No database file: `setup` cannot be read, so `--open` fails before the browser check.
    let out = run(&["--open"], &[("DISPLAY", ":0".to_owned())])?;
    assert_eq!(
        (out.stdout.as_str(), out.code),
        (format!("{FAILED}\n").as_str(), Some(1))
    );
    assert!(out.stderr.is_empty(), "{}", out.stderr);
    // `--print` is init's: a failure on stderr, stdout empty.
    let out = run(&["--print"], &[])?;
    assert_eq!((out.stdout.as_str(), out.code), ("", Some(1)));
    assert!(out.stderr.contains(DATABASE_URL_FILE), "{}", out.stderr);
    Ok(())
}

/// A stand-in for `serve`'s ops listener: answers every connection `200` (a ready `/readyz`), on a thread of its
/// own for the rest of the test.
fn ops_listener() -> Result<SocketAddr, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    Ok(addr)
}

/// An address nothing listens on: a port bound and let go.
fn stopped_listener() -> Result<SocketAddr, Box<dyn Error>> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?)
}

/// What the stand-in `xdg-open` leaves: its argument (`opened`), and `BROWSER` with its pid and process group
/// (`seen`).
struct Logs {
    opened: PathBuf,
    seen: PathBuf,
}

/// A folder for the URL files and a `bin/xdg-open` that appends its one argument to `opened` and prints it on its
/// own stdout and stderr too: the command must discard both (R1), so the link reaches only the opener's argv.
fn install(db: &TestDb) -> Result<(Logs, Env), Box<dyn Error>> {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("platformd-setup-{}", db.name));
    std::fs::create_dir_all(dir.join("bin"))?;
    let admin = db.admin_options();
    let mut env = vec![];
    for (var, role) in [
        (APP_URL_FILE, Role::App),
        (XORG_URL_FILE, Role::CrossOrg),
        (POSITION_URL_FILE, Role::Position),
        (HOUSEKEEPING_URL_FILE, Role::Housekeeping),
    ] {
        let url = format!(
            "postgres://{}:{TEST_PASSWORD}@{}:{}/{}",
            role.name(),
            admin.get_host(),
            admin.get_port(),
            db.name
        );
        let file = dir.join(role.name());
        std::fs::write(&file, url)?;
        env.push((var, file.display().to_string()));
    }
    let opener = dir.join("bin/xdg-open");
    let log = dir.join("opened");
    let seen = dir.join("seen");
    std::fs::write(
        &opener,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\nprintf 'browser=%s pid=%s pgid=%s\\n' \"${{BROWSER-unset}}\" \"$$\" \"$(ps -o pgid= -p $$ | tr -d ' ')\" >> '{}'\nprintf '%s\\n' \"$1\"\nprintf '%s\\n' \"$1\" >&2\n",
            log.display(),
            seen.display()
        ),
    )?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&opener, std::fs::Permissions::from_mode(0o755))?;
    }
    env.push((
        "PATH",
        format!("{}:/usr/bin:/bin", dir.join("bin").display()),
    ));
    Ok((Logs { opened: log, seen }, env))
}

/// How many rows `install_settings` and `setup_links` hold.
async fn rows(db: &TestDb) -> Result<(i64, i64), Box<dyn Error>> {
    let mut conn = sqlx::PgConnection::connect_with(&db.admin_options()).await?;
    let settings: i64 = sqlx::query_scalar("SELECT count(*) FROM install_settings")
        .fetch_one(&mut conn)
        .await?;
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM setup_links")
        .fetch_one(&mut conn)
        .await?;
    conn.close().await?;
    Ok((settings, links))
}

// The child blocks this thread while the test's own pool stays idle; a worker of its own keeps it simple.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_and_print_follow_setup_and_the_browser_check() -> TestResult {
    let db = TestDb::new().await?;
    let (logs, mut env) = install(&db)?;
    let log = logs.opened;
    let fresh = rows(&db).await?;
    // A stopped server with its database still up: `setup` cannot be read (I4), so `--open` fails before the
    // browser check and makes no link (Fable 9dc12f3cf finding 1).
    let mut stopped = env.clone();
    stopped.push((LISTEN_OPS, stopped_listener()?.to_string()));
    stopped.push(("DISPLAY", ":0".to_owned()));
    let out = run(&["--open"], &stopped)?;
    assert_eq!(
        (out.stdout.as_str(), out.code),
        (format!("{FAILED}\n").as_str(), Some(1)),
        "{}",
        out.stderr
    );
    assert!(!log.exists());
    assert_eq!(rows(&db).await?, fresh);
    env.push((LISTEN_OPS, ops_listener()?.to_string()));
    let with = |extra: &[(&'static str, &str)]| {
        let mut e = env.clone();
        e.extend(extra.iter().map(|(k, v)| (*k, (*v).to_owned())));
        e
    };
    let line = |l: &str| format!("{l}\n");

    // Pending, no display, or over SSH: no browser, and no link is made (`init` never ran).
    for extra in [&[][..], &[("DISPLAY", ":0"), ("SSH_TTY", "/dev/pts/1")]] {
        let out = run(&["--open"], &with(extra))?;
        assert_eq!(
            (out.stdout, out.code),
            (line(NO_BROWSER), Some(4)),
            "{extra:?}"
        );
    }
    assert!(!log.exists());
    assert_eq!(rows(&db).await?, fresh);

    // With a display: init makes the link and it reaches only the opener's argv (the stand-in prints it on its
    // stdout and stderr, which the command discards); `BROWSER` is removed and the opener has its own group.
    let out = run(&["--open"], &with(&[("DISPLAY", ":0"), ("BROWSER", "x")]))?;
    assert_eq!(
        (out.stdout.as_str(), out.code),
        (line(OPENED).as_str(), Some(0)),
        "{}",
        out.stderr
    );
    assert!(out.stderr.is_empty(), "{}", out.stderr);
    let opened = std::fs::read_to_string(&log)?;
    assert_eq!(opened.lines().count(), 1, "{opened}");
    assert!(
        opened.starts_with("http://localhost:8470/setup/"),
        "{opened}"
    );
    let seen = std::fs::read_to_string(&logs.seen)?;
    let fields: Vec<&str> = seen.split_whitespace().collect();
    assert_eq!(fields.len(), 3, "{seen}");
    assert_eq!(fields[0], "browser=unset", "{seen}");
    let pid = fields[1].strip_prefix("pid=").ok_or("no pid")?;
    assert_eq!(fields[2], format!("pgid={pid}"), "{seen}");

    // `--print`: the link on stdout, init's other lines on stderr.
    let out = run(&["--print"], &env)?;
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    assert_eq!(out.stdout.lines().count(), 1, "{}", out.stdout);
    assert!(
        out.stdout.starts_with("http://localhost:8470/setup/"),
        "{}",
        out.stdout
    );
    assert_ne!(out.stdout, opened, "a second init makes a new link");
    assert!(out.stderr.contains("organization: "), "{}", out.stderr);

    // The organization's row makes setup done: both answer so and run no init.
    let org: uuid::Uuid = {
        let mut conn = sqlx::PgConnection::connect_with(&db.admin_options()).await?;
        let id: String =
            sqlx::query_scalar("SELECT value FROM install_settings WHERE key = 'org_id'")
                .fetch_one(&mut conn)
                .await?;
        conn.close().await?;
        id.parse()?
    };
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let before = rows(&db).await?;
    for args in [&["--open"][..], &["--print"]] {
        let out = run(args, &with(&[("DISPLAY", ":0")]))?;
        assert_eq!(
            (out.stdout, out.code),
            (line(ALREADY_DONE), Some(0)),
            "{args:?}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&log)?,
        opened,
        "the opener ran once"
    );
    assert_eq!(rows(&db).await?, before);
    Ok(())
}
