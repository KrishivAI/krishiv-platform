// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Tests of the machine checks (`doctor.rs`), on a machine made of maps.
#![expect(clippy::unwrap_used, reason = "tests")]

use super::*;

#[derive(Default)]
struct Fake {
    /// By the whole command line.
    runs: BTreeMap<String, String>,
    env: BTreeMap<String, String>,
    files: Vec<String>,
    open: Vec<(String, u16)>,
}

impl Machine for Fake {
    fn run(&self, program: &str, args: &[&str]) -> Option<String> {
        self.runs
            .get(&format!("{program} {}", args.join(" ")))
            .cloned()
    }
    fn env(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }
    fn can_read(&self, path: &str) -> bool {
        self.files.iter().any(|f| f == path)
    }
    fn connects(&self, host: &str, port: u16) -> bool {
        self.open.iter().any(|(h, p)| h == host && *p == port)
    }
}

const DF: &str =
    "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda 900000000 1 52428800 1% /";

/// A machine with everything, at the pins of `pins()`.
fn good() -> Fake {
    let runs = [
        ("rustc --version", "rustc 1.99.1 (abc 2026-11-01)"),
        ("git rev-parse --git-path hooks", ".githooks"),
        (
            "cargo-nextest nextest --version",
            "cargo-nextest 0.9.152 (abc)\nrelease: 0.9.152",
        ),
        ("cargo-deny --version", "cargo-deny 0.22.3"),
        ("cargo-sqlx sqlx --version", "sqlx-cli-sqlx 0.9.1"),
        ("df -Pk /repo", DF),
        ("docker version --format {{.Server.Version}}", "29.0.0"),
        ("gitleaks version", "8.30.0"),
        ("git config --type=path krishiv.privateTermsFile", "/terms"),
        ("node --version", "v26.15.0"),
        ("pnpm --version", "12.22.0"),
    ];
    Fake {
        runs: runs.map(|(c, o)| (c.to_owned(), o.to_owned())).into(),
        env: [(
            DATABASE_URL.to_owned(),
            "postgres://u:s3cret@db:5433/x".to_owned(),
        )]
        .into(),
        files: vec!["/terms".to_owned()],
        open: vec![("db".to_owned(), 5433)],
    }
}

fn pins() -> Pins {
    [
        ("rustc", "1.99.1"),
        ("cargo-nextest", "0.9.152"),
        ("cargo-deny", "0.22.3"),
        ("sqlx-cli", "0.9.1"),
        ("node", "26.15.0"),
        ("pnpm", "12.22.0"),
    ]
    .map(|(t, v)| (t.to_owned(), v.to_owned()))
    .into()
}

fn finding(m: &Fake, name: &str) -> Finding {
    let all = checks(m, &pins(), "/repo");
    all.into_iter().find(|(n, _)| *n == name).unwrap().1
}

#[test]
fn a_ready_machine_passes() {
    let (text, failed) = render(&checks(&good(), &pins(), "/repo"));
    assert!(failed.is_empty(), "{text}");
    assert!(text.lines().all(|l| l.starts_with("ok    ")), "{text}");
    assert_eq!(text.lines().count(), 12);
}

#[test]
fn an_empty_machine_fails_with_a_fix_for_each() {
    let (text, failed) = render(&checks(&Fake::default(), &pins(), "/repo"));
    assert_eq!(
        failed,
        ["rustc", "hooks", "cargo-nextest", "cargo-deny", "database"]
    );
    assert_eq!(text.matches("\n      fix: ").count(), 12, "{text}");
    assert!(
        text.contains("cargo install sqlx-cli --version 0.9.1 --locked"),
        "{text}"
    );
}

#[test]
fn another_version_than_the_pin_is_named() {
    let mut m = good();
    m.runs
        .insert("rustc --version".into(), "rustc 1.98.0 (x)".into());
    m.runs.insert("node --version".into(), "v24.1.0".into());
    m.runs
        .insert("cargo-deny --version".into(), "who knows".into());
    assert!(
        matches!(finding(&m, "rustc"), Finding::Fail(w, _) if w == "1.98.0 found, 1.99.1 pinned")
    );
    assert!(
        matches!(finding(&m, "node"), Finding::Note(w, _) if w == "24.1.0 found, 26.15.0 pinned")
    );
    assert!(
        matches!(finding(&m, "cargo-deny"), Finding::Fail(w, _) if w == "who knows found, 0.22.3 pinned")
    );
}

#[test]
fn only_the_hooks_of_this_checkout_are_on() {
    let mut m = good();
    m.runs.insert(
        "git rev-parse --git-path hooks".into(),
        "/repo/.git/hooks".into(),
    );
    assert!(matches!(finding(&m, "hooks"), Finding::Fail(..)));
    m.runs.insert(
        "git rev-parse --git-path hooks".into(),
        "/main/.githooks".into(),
    );
    assert!(matches!(finding(&m, "hooks"), Finding::Note(w, _) if w.ends_with("/main/.githooks")));
    m.runs.insert(
        "git rev-parse --git-path hooks".into(),
        "/repo/.githooks".into(),
    );
    assert!(matches!(finding(&m, "hooks"), Finding::Ok(_)));
}

#[test]
fn a_private_terms_file_that_is_gone_fails() {
    let mut m = good();
    m.files.clear();
    assert!(matches!(finding(&m, "private terms"), Finding::Fail(..)));
}

#[test]
fn the_private_terms_list_is_found_as_the_push_hook_finds_it() {
    let mut m = good();
    // The variable wins over the setting; an empty one does not count.
    m.env.insert(PRIVATE_TERMS.into(), "/gone".into());
    assert!(matches!(finding(&m, "private terms"), Finding::Fail(..)));
    m.env.insert(PRIVATE_TERMS.into(), String::new());
    assert!(matches!(finding(&m, "private terms"), Finding::Ok(_)));
    // /dev/null means "no list".
    m.env.insert(PRIVATE_TERMS.into(), "/dev/null".into());
    assert!(matches!(finding(&m, "private terms"), Finding::Note(..)));
}

#[test]
fn a_pin_is_the_version_line_right_after_its_name() {
    let mut pins = Pins::new();
    renovate_pins(
        "# depName=a\n# depName=b x\n  v=\"1.2.3\"\n# depName=c\nother\nv=9.9.9\nv=8.8.8\n",
        &mut pins,
    );
    assert_eq!(pins, [("b".to_owned(), "1.2.3".to_owned())].into());
}

#[test]
fn the_database_must_answer_and_its_password_stays_out() {
    let mut m = good();
    m.open.clear();
    let closed = finding(&m, "database");
    assert!(matches!(&closed, Finding::Fail(what, _) if what == "nothing answers on db:5433"));
    m.env
        .insert(DATABASE_URL.into(), "mysql://u:s3cret@db/x".into());
    let other = finding(&m, "database");
    assert!(matches!(&other, Finding::Fail(what, _) if !what.contains("s3cret")));
    m.env
        .insert(DATABASE_URL.into(), "postgres://someone:77/x@db/x".into());
    let unescaped = finding(&m, "database");
    assert!(matches!(&unescaped, Finding::Fail(what, _)
        if what.contains("percent-encode") && !what.contains("77") && !what.contains("someone")));
}

#[test]
fn hosts_and_ports() {
    for (url, want) in [
        ("postgres://u:p@h:1/x", Some(("h", 1))),
        ("postgresql://h", Some(("h", 5432))),
        ("postgres://u:p@w@h/x?a=b", Some(("h", 5432))),
        ("postgres://u@[::1]:7/x", Some(("::1", 7))),
        ("postgres://[::1]", Some(("::1", 5432))),
        ("postgres://[::1]7", None),
        ("postgres:///x", None),
        ("postgres://h:port/x", None),
        ("h:5432", None),
        // An unescaped `/`, `?` or `#` in the password: neither the user nor the password may pass for the host.
        ("postgres://user:12/3@host/db", None),
        ("postgres://user:12?3@host/db", None),
        ("postgres://user:12#3@host/db", None),
        ("postgres://u:p@1/x@host/db", None),
        ("postgres://user:12%2F3@host/db", Some(("host", 5432))),
    ] {
        let want = want.map(|(h, p)| (h.to_owned(), p));
        assert_eq!(host_port(url), want, "{url}");
    }
}

#[test]
fn little_space_is_a_note_and_the_target_folder_counts() {
    assert_eq!(
        finding(&good(), "disk"),
        Finding::Ok("50 GB free".to_owned())
    );
    let mut m = good();
    m.env.insert("CARGO_TARGET_DIR".into(), "/t".into());
    // Not there before the first build: the root's disk counts.
    assert!(matches!(finding(&m, "disk"), Finding::Ok(_)));
    m.runs
        .insert("df -Pk /t".into(), DF.replace("52428800", "1048576"));
    assert!(matches!(finding(&m, "disk"), Finding::Note(w, _) if w.starts_with("1 GB free")));
}

#[test]
fn the_repository_holds_every_pin() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let pins = read_pins(root).unwrap();
    for (tool, version) in &pins {
        assert!(
            version.starts_with(|c: char| c.is_ascii_digit()),
            "{tool} {version}"
        );
    }
}

#[test]
fn a_pin_is_one_exact_version() {
    for pin in ["1.99.1", "26.15.0", "1.0.0-rc.1"] {
        assert!(is_exact(pin), "{pin}");
    }
    for pin in ["stable", ">=26", "^1.2.3", "26", "1.99", "1.x.0", ""] {
        assert!(!is_exact(pin), "{pin}");
    }
}

#[test]
fn a_pin_that_moved_is_an_error_and_so_is_an_argument() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path();
    for (rel, text) in [
        (
            ".github/workflows/ci.yml",
            "# renovate: depName=sqlx-cli\nv=1.0.0\n",
        ),
        (
            ".github/scripts/ci-tool.sh",
            "# renovate: depName=cargo-nextest\n# moved\n",
        ),
        ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.99.1\"\n"),
        ("ui/package.json", "{}"),
    ] {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let e = read_pins(dir).unwrap_err();
    assert!(e[0].contains("no pinned version of cargo-nextest"), "{e:?}");
    std::fs::write(
        dir.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"stable\"\n",
    )
    .unwrap();
    let e = read_pins(dir).unwrap_err();
    assert!(e[0].contains("the pin of rustc is `stable`"), "{e:?}");
    assert!(command(dir, &["x".to_owned()]).is_err());
}

#[test]
fn this_machine_can_be_asked() {
    let m = Real {
        root: Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf(),
    };
    assert!(
        m.run("git", &["--version"])
            .unwrap()
            .starts_with("git version")
    );
    assert_eq!(m.run("git", &["no-such-command"]), None);
    assert_eq!(m.run("no-such-program-krishiv", &[]), None);
    assert!(!m.can_read("no-such-file-krishiv"));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    assert!(m.connects("127.0.0.1", port));
    drop(listener);
    assert!(!m.connects("127.0.0.1", port));
}
