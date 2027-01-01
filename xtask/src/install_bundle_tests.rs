// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Tests of the bundle renderer, and of the rendered `install.sh` and host CLI run by `sh` against stub
//! `docker`, `curl`, `ss`, `df`, `xdg-open`, `setsid` and `sleep` (I11). The scripts see a `PATH` of the
//! stubs plus links to a fixed list of system tools, so a real Docker on the machine is never reached.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::{
    Binaries, Binary, Bundle, COMPOSE_TEMPLATE, HOST_CLI, INSTALL_TEMPLATE, Images, ROLES_SQL,
    Release, Templates, check_image, command, render, sha256_hex,
};

fn ok<T, E: std::fmt::Debug>(r: Result<T, E>) -> T {
    r.unwrap_or_else(|e| unreachable!("{e:?}"))
}

fn root() -> PathBuf {
    // Canonical, so the paths the scripts print (they resolve --dir) compare equal.
    let r = crate::files::test_root();
    std::fs::canonicalize(&r).unwrap_or(r)
}

fn read(p: &Path) -> String {
    ok(std::fs::read_to_string(p))
}

fn digest(c: char) -> String {
    std::iter::repeat_n(c, 64).collect()
}

fn release(binary_sha: &str) -> Release {
    let bin = Binary {
        url: "https://example.invalid/0.1.0/platformd.tar.gz".to_owned(),
        sha256: binary_sha.to_owned(),
    };
    Release {
        version: "0.1.0".to_owned(),
        compose_url: "https://example.invalid/0.1.0/compose.yml".to_owned(),
        images: Images {
            platformd: format!("ghcr.io/krishivai/platformd@sha256:{}", digest('a')),
            postgres: format!("docker.io/library/postgres@sha256:{}", digest('c')),
            minio: format!("localhost:5000/minio/minio@sha256:{}", digest('d')),
            dataplane: format!("ghcr.io/krishivai/dataplane@sha256:{}", digest('b')),
        },
        binary: Binaries {
            x86_64: bin.clone(),
            aarch64: bin,
        },
    }
}

fn templates() -> (String, String, String, String) {
    let r = root();
    (
        read(&r.join(COMPOSE_TEMPLATE)),
        read(&r.join(INSTALL_TEMPLATE)),
        read(&r.join(HOST_CLI)),
        read(&r.join(ROLES_SQL)),
    )
}

fn render_repo(release: &Release) -> Bundle {
    let (compose, install, host_cli, roles_sql) = templates();
    ok(render(
        release,
        &Templates {
            compose: &compose,
            install: &install,
            host_cli: &host_cli,
            roles_sql: &roles_sql,
        },
        &sha256_hex,
    ))
}

fn sh_syntax_ok(path: &Path) -> bool {
    ok(Command::new("sh").arg("-n").arg(path).status()).success()
}

#[test]
fn renders_the_repository_templates_with_every_image_by_digest() {
    let rel = release(&digest('e'));
    let b = render_repo(&rel);
    assert!(!b.compose.contains("@@") && !b.install.contains("@@"));
    for image in [
        &rel.images.platformd,
        &rel.images.postgres,
        &rel.images.minio,
        &rel.images.dataplane,
    ] {
        assert!(b.compose.contains(&format!("\"{image}\"")), "{image}");
        assert!(b.install.contains(&format!("='{image}'")), "{image}");
    }
    let sum = ok(sha256_hex(b.compose.as_bytes()));
    assert!(b.install.contains(&format!("COMPOSE_SHA256='{sum}'")));
    assert!(b.install.contains(
        "SIGNER_IDENTITY='https://github.com/KrishivAI/krishiv-platform/.github/workflows/release.yml@refs/tags/v0.1.0'"
    ));
    // The host CLI is carried whole, once, inside the here-document.
    let (_, _, host_cli, roles_sql) = templates();
    assert_eq!(b.install.matches(host_cli.trim_end()).count(), 1);
    assert_eq!(b.install.matches(roles_sql.trim_end()).count(), 1);
    assert!(
        !b.install
            .lines()
            .any(|l| !l.trim_start().starts_with('#') && l.contains("sudo")),
        "install.sh runs sudo"
    );
    let dir = crate::files::scratch_dir("bundle-syntax");
    ok(std::fs::write(dir.join("install.sh"), &b.install));
    assert!(sh_syntax_ok(&dir.join("install.sh")));
    assert!(sh_syntax_ok(&root().join(HOST_CLI)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The lines of one service of a compose file, from its `  name:` line to the next service, top-level key or
/// two-space comment (such a comment introduces the next service, so it is not part of this one).
fn compose_service<'a>(compose: &'a str, name: &str) -> Vec<&'a str> {
    let head = format!("  {name}:");
    compose
        .lines()
        .skip_while(|l| *l != head)
        .enumerate()
        .take_while(|(i, l)| *i == 0 || l.is_empty() || l.starts_with("   "))
        .map(|(_, l)| l)
        .collect()
}

#[test]
fn only_the_one_off_services_hold_the_owners_url() {
    let b = render_repo(&release(&digest('e')));
    let platformd = compose_service(&b.compose, "platformd");
    let migrate = compose_service(&b.compose, "migrate");
    assert!(
        platformd.iter().any(|l| l.contains("command: [\"serve\"]")),
        "{platformd:?}"
    );
    assert!(
        !platformd
            .iter()
            .any(|l| l.contains("database_owner_url") || l.contains("OWNER_URL")),
        "{platformd:?}"
    );
    for want in [
        "command: [\"migrate\"]",
        "profiles: [\"migrate\"]",
        "KRISHIV_DATABASE_OWNER_URL_FILE: /run/secrets/database_owner_url",
        "- database_owner_url",
    ] {
        assert!(
            migrate.iter().any(|l| l.trim() == want),
            "{want} not in {migrate:?}"
        );
    }
    // A one-off: no port, no restart, no other role's URL.
    assert!(
        !migrate
            .iter()
            .any(|l| l.contains("ports:") || l.contains("restart:") || l.contains("_APP_URL")),
        "{migrate:?}"
    );
    assert_eq!(
        b.compose.matches("database_owner_url").count(),
        6,
        "the variable and the secret of the two one-off services, its definition and its file"
    );
}

/// Every published port is on the host's loopback, and the object store answers one page only, the console's.
#[test]
fn ports_are_on_loopback_and_the_object_store_takes_the_consoles_origin_only() {
    let b = render_repo(&release(&digest('e')));
    let lines = |service: &str| -> Vec<String> {
        compose_service(&b.compose, service)
            .iter()
            .map(|l| l.trim().to_owned())
            .collect()
    };
    let ports = |service: &str| -> Vec<String> {
        lines(service)
            .into_iter()
            .skip_while(|l| l != "ports:")
            .skip(1)
            .take_while(|l| l.starts_with("- "))
            .collect()
    };
    assert_eq!(
        ports("platformd"),
        ["- \"127.0.0.1:8470:8470\"", "- \"127.0.0.1:8471:8471\""]
    );
    assert_eq!(ports("minio"), ["- \"127.0.0.1:8473:9000\""]);
    assert!(ports("postgres").is_empty());
    let origins: Vec<String> = lines("minio")
        .into_iter()
        .filter(|l| l.starts_with("MINIO_API_CORS_ALLOW_ORIGIN:"))
        .collect();
    assert_eq!(
        origins,
        ["MINIO_API_CORS_ALLOW_ORIGIN: http://localhost:8470"]
    );
    assert!(
        lines("platformd")
            .contains(&"KRISHIV_OBJECT_STORE_PUBLIC_URL: http://localhost:8473".to_owned())
    );
    // URLs are signed with keys minio's own STS cuts, never with the install's one key.
    for setting in [
        "KRISHIV_OBJECT_STORE_KEY_MODE: sts",
        "KRISHIV_OBJECT_STORE_STS_DIALECT: minio",
    ] {
        assert!(
            lines("platformd").contains(&setting.to_owned()),
            "{setting}"
        );
    }
    // Nothing else makes the bucket of the form's own store.
    assert!(lines("platformd").contains(&"KRISHIV_OBJECT_STORE_MAKE_BUCKET: \"true\"".to_owned()));
}

#[test]
fn refuses_an_image_by_tag_or_with_a_bad_digest() {
    let d = digest('a');
    assert!(check_image(&format!("ghcr.io/x/platformd@sha256:{d}")).is_ok());
    assert!(check_image(&format!("localhost:5000/platformd@sha256:{d}")).is_ok());
    for bad in [
        "ghcr.io/x/platformd:0.1.0".to_owned(),
        "ghcr.io/x/platformd:latest".to_owned(),
        format!("ghcr.io/x/platformd:0.1.0@sha256:{d}"),
        format!("ghcr.io/x/platformd@sha512:{d}"),
        format!("ghcr.io/x/platformd@sha256:{}", &d[1..]),
        format!("ghcr.io/x/platformd@sha256:{}", d.to_uppercase()),
        format!("@sha256:{d}"),
        format!("ghcr.io/x/plat'formd@sha256:{d}"),
    ] {
        assert!(check_image(&bad).is_err(), "{bad}");
    }
}

#[test]
fn refuses_a_release_file_with_anything_unpinned() {
    let mut rel = release("not-a-sum");
    rel.version = "0.1".to_owned();
    rel.compose_url = "http://example.invalid/compose.yml".to_owned();
    rel.binary.aarch64.url = "https://example.invalid/a b".to_owned();
    rel.images.minio = "minio/minio:latest".to_owned();
    let (compose, install, host_cli, roles_sql) = templates();
    let t = Templates {
        compose: &compose,
        install: &install,
        host_cli: &host_cli,
        roles_sql: &roles_sql,
    };
    let errors = render(&rel, &t, &sha256_hex).err().unwrap_or_default();
    let all = errors.join("\n");
    for want in [
        "version `0.1`",
        "compose_url `http://",
        "binary.aarch64.url",
        "binary.x86_64.sha256",
        "binary.aarch64.sha256",
        "images.minio `minio/minio:latest`: no digest",
    ] {
        assert!(all.contains(want), "{want} not in:\n{all}");
    }
}

#[test]
fn refuses_a_placeholder_left_over_or_missing() {
    let rel = release(&digest('e'));
    let (compose, install, host_cli, roles_sql) = templates();
    let no_roles = install.replace("@@ROLES_SQL@@\n", "");
    let stray = format!("{host_cli}# @@STRAY@@\n");
    let early_eof = format!("{host_cli}KRISHIV_HOST_CLI_EOF\n");
    let no_minio = compose.replace("@@IMAGE_MINIO@@", "minio");
    let no_sha = install.replace("@@COMPOSE_SHA256@@", "");
    for (c, i, h, want) in [
        (
            &compose,
            &install,
            &stray,
            "install.sh: placeholders left over: @@STRAY@@",
        ),
        (
            &compose,
            &install,
            &early_eof,
            "would end install.sh's here-document",
        ),
        (&no_minio, &install, &host_cli, "no @@IMAGE_MINIO@@ to fill"),
        (
            &compose,
            &no_roles,
            &host_cli,
            "no @@ROLES_SQL@@ line to fill",
        ),
        (
            &compose,
            &no_sha,
            &host_cli,
            "no @@COMPOSE_SHA256@@ to fill",
        ),
    ] {
        let t = Templates {
            compose: c,
            install: i,
            host_cli: h,
            roles_sql: &roles_sql,
        };
        let all = render(&rel, &t, &sha256_hex)
            .err()
            .unwrap_or_default()
            .join("\n");
        assert!(all.contains(want), "{want} not in:\n{all}");
    }
    // The roles SQL is carried in its own here-document, with the same two refusals.
    let stray = format!("{roles_sql}-- @@STRAY@@\n");
    let early_eof = format!("{roles_sql}KRISHIV_ROLES_SQL_EOF\n");
    for (r, want) in [
        (&stray, "install.sh: placeholders left over: @@STRAY@@"),
        (&early_eof, "would end install.sh's here-document"),
    ] {
        let t = Templates {
            compose: &compose,
            install: &install,
            host_cli: &host_cli,
            roles_sql: r,
        };
        let all = render(&rel, &t, &sha256_hex)
            .err()
            .unwrap_or_default()
            .join("\n");
        assert!(all.contains(want), "{want} not in:\n{all}");
    }
}

#[test]
fn the_command_writes_both_files_and_an_executable_installer() {
    let dir = crate::files::scratch_dir("bundle-command");
    let rel = release(&digest('e'));
    let toml = format!(
        "version = \"0.1.0\"\ncompose_url = \"{}\"\n[images]\nplatformd = \"{}\"\n\
         postgres = \"{}\"\nminio = \"{}\"\ndataplane = \"{}\"\n[binary.x86_64]\nurl = \"{}\"\nsha256 = \"{}\"\n\
         [binary.aarch64]\nurl = \"{}\"\nsha256 = \"{}\"\n",
        rel.compose_url,
        rel.images.platformd,
        rel.images.postgres,
        rel.images.minio,
        rel.images.dataplane,
        rel.binary.x86_64.url,
        rel.binary.x86_64.sha256,
        rel.binary.aarch64.url,
        rel.binary.aarch64.sha256,
    );
    ok(std::fs::write(dir.join("release.toml"), toml));
    let out = dir.join("out");
    let arg = |p: &Path| p.display().to_string();
    let args = [
        "--release".to_owned(),
        arg(&dir.join("release.toml")),
        "--out".to_owned(),
        arg(&out),
    ];
    ok(command(&root(), &args));
    let b = render_repo(&rel);
    assert_eq!(read(&out.join("compose.yml")), b.compose);
    assert_eq!(read(&out.join("install.sh")), b.install);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = ok(std::fs::metadata(out.join("install.sh")))
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
    }
    assert!(command(&root(), &args[..2]).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- The scripts, run by sh against stubs. ----

/// System tools the scripts may use; each is linked into the test's `PATH` from the machine's own.
const TOOLS: &[&str] = &[
    "sh",
    "cat",
    "sed",
    "awk",
    "grep",
    "mkdir",
    "rm",
    "cp",
    "mv",
    "chmod",
    "ln",
    "od",
    "tr",
    "head",
    "tail",
    "dirname",
    "ls",
    "cut",
    "date",
    "sha256sum",
    "cksum",
    "tar",
    "gzip",
    "uname",
    "touch",
    "true",
    "false",
    "wc",
    "env",
    "mktemp",
];

const DOCKER: &str = r#"#!/bin/sh
S=$STUB
echo "$*" >>"$S/docker.log"
case " $* " in *" root-key "*) printf '%s\n' "$@" >"$S/root-key.args" ;; esac
[ -f "$S/docker_down" ] && exit 1
case " $* " in
  *" version --format "*) cat "$S/docker_version" 2>/dev/null || echo 27.3.1 ;;
  " compose version --short ") echo 2.29.7 ;;
  *" ps --status running -q platformd "*) [ -f "$S/running" ] && echo c0ffee; true ;;
  *" ps -a --filter "*" --format "*) cat "$S/project_dir" 2>/dev/null; true ;;
  *" ps -aq "* | *" volume ls "*) cat "$S/project_objects" 2>/dev/null; true ;;
  *" volume rm "*) true ;;
  *" exec -T platformd platformd admin init "*)
    a="$*"; echo "${a#*platformd platformd }" >>"$S/init.log"
    echo 'http://localhost:8470/setup#t=ADMINLINK' ;;
  *" exec -T platformd platformd admin root-key "*) true ;;
  *" platformd backup role-sql "*) echo 'SELECT 1; -- the roles' ;;
  *" platformd backup init "*)
    [ -f "$S/backup_init_fails" ] && { echo 'platformd backup: refused, and why' >&2; exit 1; }
    printf 'WORKERKEY\nkit line 1\nkit line 2\n' ;;
  *" platformd backup kit "*)
    [ -f "$S/backup_kit_fails" ] && { echo 'platformd backup: another install' >&2; exit 1; }
    echo "new of: $(cat)" ;;
  *" stop backup-worker "*) true ;;
  *" up "*" backup-worker "*) [ -f "$S/worker_fails" ] && exit 1; true ;;
  *" init --no-link "*) [ -f "$S/init_no_link_fails" ] && exit 1; touch "$S/inited" ;;
  *" init --print-link "*)
    [ -f "$S/init_sets_done" ] && echo done >"$S/setup"
    [ -f "$S/init_fails" ] && { echo 'refused: SECRETLINK never printed' >&2; exit 1; }
    echo 'http://localhost:8470/setup#t=SECRETLINK' ;;
  *" status --json "*)
    [ -f "$S/platformd_down" ] && exit 1
    ready=false; [ -f "$S/ready" ] && ready=true
    r=
    case " $* " in *" --host-reason public_port_not_loopback "*) ready=false; r=',"reasons":["public_port_not_loopback"]' ;; esac
    [ "$ready" = false ] && [ -z "$r" ] && r=',"reasons":["database_unreachable"]'
    printf '{"version":"%s","form":"compose","ready":%s%s,"setup":"%s","console":"http://localhost:8470","mcp":"http://localhost:8470/w/default/mcp","telemetry":"off"}\n' \
      "$(cat "$S/version" 2>/dev/null || echo 0.1.0)" "$ready" "$r" "$(cat "$S/setup" 2>/dev/null || echo pending)" ;;
  *" port platformd "*) for a; do p=$a; done; echo "$(cat "$S/publish_host" 2>/dev/null || echo 127.0.0.1):$p" ;;
  *" down "*) touch "$S/down"; [ -f "$S/down_fails" ] && exit 1; rm -f "$S/project_objects" "$S/running" ;;
  *" run --rm --no-deps -T migrate "*)
    [ -f "$S/migrate_fails" ] && {
      echo 'migrate: connecting to postgres://krishiv_platform_owner:OWNERSECRET@postgres:5432/krishiv' >&2
      echo 'migrate: dsn host=postgres user=krishiv_platform_owner password=KEYWORDSECRET dbname=krishiv' >&2
      echo 'migrate: error: relation "x" already exists' >&2
      exit 1
    }
    touch "$S/migrated" ;;
  *" run --rm --no-deps -T restore restore "*)
    a=${*#* restore restore }; echo "$a" >>"$S/restore.log"
    case $a in prepare* | 'authority '[!-]*) cat >"$S/kit_seen" ;; esac
    for f in $(cat "$S/restore_fails" 2>/dev/null); do
      case $a in $f*) echo "platformd restore: $f refused" >&2; exit 1 ;; esac
    done
    case $a in held) cat "$S/held" 2>/dev/null || if [ -s "$S/db/krishiv" ]; then echo released; else echo held; fi ;; *) echo "did ${a%% *}" ;; esac ;;
  *" exec -T postgres psql "*" -d postgres "*)
    mkdir -p "$S/db"
    while read -r line; do
      echo "$line" >>"$S/restore.sql"
      one=$(echo "$line" | tr -d '";' | cut -d' ' -f3); last=$(echo "$line" | tr -d '";'); last=${last##* }
      case $line in
        SELECT*) ls "$S/db" ;;
        CREATE*) touch "$S/db/$one" ;;
        DROP*) rm -f "$S/db/$last" ;;
        ALTER*) [ -f "$S/rename_fails" ] && exit 1; mv "$S/db/$one" "$S/db/$last" ;;
      esac
    done ;;
  *" exec -T postgres psql "*)
    cat >"$S/psql.sql"
    [ -f "$S/psql_fails" ] && exit 1
    true ;;
  *" up "*) [ -f "$S/up_fails" ] && exit 1; touch "$S/up" "$S/ready" "$S/running" ;;
  *" stop "*) rm -f "$S/ready" "$S/running" ;;
  *) echo "docker stub: unexpected: $*" >&2; exit 99 ;;
esac
"#;

const CURL: &str = r#"#!/bin/sh
out=; url=
while [ $# -gt 0 ]; do
  case $1 in -o | --proto) [ "$1" = -o ] && out=$2; shift 2 ;; -*) shift ;; *) url=$1; shift ;; esac
done
echo "$url" >>"$STUB/curl.log"
case $url in
  http://127.0.0.1:8471/readyz) [ -f "$STUB/ready" ] ;;
  *) f="$STUB/www/${url##*/}"; [ -f "$f" ] || exit 22; cp "$f" "$out" ;;
esac
"#;

const SS: &str = r#"#!/bin/sh
echo 'State Recv-Q Send-Q Local-Address:Port Peer-Address:Port'
for p in $(cat "$STUB/busy_ports" 2>/dev/null); do echo "LISTEN 0 4096 0.0.0.0:$p 0.0.0.0:*"; done
"#;

const DF: &str = r#"#!/bin/sh
echo "$*" >>"$STUB/df.log"
echo 'Filesystem 1024-blocks Used Available Capacity Mounted-on'
echo "/dev/stub 100000000 0 $(cat "$STUB/df_avail" 2>/dev/null || echo 50000000) 1% /"
"#;

const OPENER: &str = r#"#!/bin/sh
printf '%s|BROWSER=%s\n' "$*" "${BROWSER:-}" >>"$STUB/opener.log"
if [ -f "$STUB/opener_hangs" ]; then echo $$ >"$STUB/opener.pid"; exec "$STUB/real/sleep" 30; fi
echo "opener says $*"
echo "opener error $*" >&2
exit "$(cat "$STUB/opener_status" 2>/dev/null || echo 0)"
"#;

const SETSID: &str = r#"#!/bin/sh
echo "$*" >>"$STUB/setsid.log"
if [ -f "$STUB/busybox_setsid" ]; then echo 'BusyBox v1.36 usage: setsid [-c] PROG ARGS'; exit 1; fi
[ "$1" = --wait ] && shift
exec "$@"
"#;

/// One test's machine: stubs, tools, a home, a served release and the stubs' state folder.
struct Machine {
    base: PathBuf,
    bin: PathBuf,
    stub: PathBuf,
    home: PathBuf,
    install: PathBuf,
}

fn which(tool: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(tool))
        .find(|p| p.is_file())
}

fn write_exec(p: &Path, text: &str) {
    ok(std::fs::write(p, text));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        ok(std::fs::set_permissions(
            p,
            std::fs::Permissions::from_mode(0o755),
        ));
    }
}

impl Machine {
    fn new(tag: &str) -> Self {
        let base = crate::files::scratch_dir(tag);
        let base = std::fs::canonicalize(&base).unwrap_or(base);
        let (bin, stub, home) = (base.join("bin"), base.join("stub"), base.join("home"));
        for d in [&bin, &stub, &home, &stub.join("www"), &stub.join("proc")] {
            ok(std::fs::create_dir_all(d));
        }
        for tool in TOOLS {
            let real = which(tool).unwrap_or_else(|| unreachable!("{tool} is not installed"));
            #[cfg(unix)]
            ok(std::os::unix::fs::symlink(real, bin.join(tool)));
        }
        for (name, text) in [
            ("docker", DOCKER),
            ("curl", CURL),
            ("ss", SS),
            ("df", DF),
            ("xdg-open", OPENER),
            ("setsid", SETSID),
            // A tenth of the time asked: the host CLI's 10-second wait takes one second.
            ("sleep", "#!/bin/sh\nexec \"$STUB/real/sleep\" 0.1\n"),
        ] {
            write_exec(&bin.join(name), text);
        }
        if let Some(real) = which("sleep") {
            #[cfg(unix)]
            {
                // Under its own name: a multi-call coreutils picks the tool by it.
                ok(std::fs::create_dir_all(stub.join("real")));
                ok(std::os::unix::fs::symlink(real, stub.join("real/sleep")));
            }
        }
        ok(std::fs::write(
            stub.join("proc/meminfo"),
            "MemTotal:       16000000 kB\n",
        ));
        let rel = release(&digest('e'));
        let b = render_repo(&rel);
        ok(std::fs::write(stub.join("www/compose.yml"), &b.compose));
        let install = base.join("dl/install.sh");
        ok(std::fs::create_dir_all(base.join("dl")));
        write_exec(&install, &b.install);
        Self {
            base,
            bin,
            stub,
            home,
            install,
        }
    }

    fn dir(&self) -> PathBuf {
        self.home.join("krishiv")
    }

    fn set(&self, name: &str, value: &str) {
        ok(std::fs::write(self.stub.join(name), value));
    }

    fn has(&self, name: &str) -> bool {
        self.stub.join(name).exists()
    }

    fn log(&self, name: &str) -> String {
        std::fs::read_to_string(self.stub.join(name)).unwrap_or_default()
    }

    /// Runs `program args` in a new session (no controlling terminal), with only the stubs and tools on PATH.
    fn run(&self, program: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        let setsid = which("setsid");
        let mut cmd = match &setsid {
            Some(s) => {
                let mut c = Command::new(s);
                c.arg("--wait").arg("sh");
                c
            }
            None => Command::new("sh"),
        };
        cmd.arg(program)
            .args(args)
            .env_clear()
            .env("PATH", &self.bin)
            .env("HOME", &self.home)
            .env("STUB", &self.stub)
            .env("KRISHIV_INSTALL_PROC", self.stub.join("proc"))
            .current_dir(&self.base);
        for (k, v) in env {
            cmd.env(k, v);
        }
        ok(cmd.output())
    }

    /// Runs install.sh on a pseudo-terminal (`script`) that answers `input`, as a person at a terminal would.
    fn install_tty(&self, args: &[&str], input: &str) -> Output {
        use std::io::Write as _;
        let script = which("script").unwrap_or_else(|| {
            unreachable!("script(1) (util-linux) is required for the pty tests")
        });
        let quote = |a: &str| format!("'{}'", a.replace('\'', r"'\''"));
        let line = std::iter::once(format!("sh {}", quote(&self.install.display().to_string())))
            .chain(args.iter().map(|a| quote(a)))
            .collect::<Vec<_>>()
            .join(" ");
        let mut child = ok(Command::new(script)
            .args(["-qec", &line, "/dev/null"])
            .env_clear()
            .env("PATH", &self.bin)
            .env("HOME", &self.home)
            .env("SHELL", "/bin/sh")
            .env("STUB", &self.stub)
            .env("KRISHIV_INSTALL_PROC", self.stub.join("proc"))
            .current_dir(&self.base)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn());
        if let Some(mut stdin) = child.stdin.take() {
            ok(stdin.write_all(input.as_bytes()));
        }
        ok(child.wait_with_output())
    }

    fn install(&self, args: &[&str]) -> Output {
        self.run(&self.install, args, &[])
    }

    /// An installed compose form without running install.sh: the host CLI, its compose file and marker.
    fn installed_cli(&self) -> PathBuf {
        let dir = self.dir();
        ok(std::fs::create_dir_all(&dir));
        ok(std::fs::create_dir_all(dir.join("bin")));
        ok(std::fs::copy(
            root().join(HOST_CLI),
            dir.join("bin/krishiv-host"),
        ));
        ok(std::fs::write(dir.join("compose.yml"), "name: krishiv\n"));
        ok(std::fs::write(
            dir.join(".install.json"),
            "{\"version\":\"0.1.0\",\"form\":\"compose\",\"compose_project\":\"krishiv\"}\n",
        ));
        self.set("ready", "");
        dir.join("bin/krishiv-host")
    }

    fn cli(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let cli = self.installed_cli();
        self.run(&cli, args, env)
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn last_line(o: &Output) -> String {
    stdout(o).lines().last().unwrap_or_default().to_owned()
}

fn json(line: &str) -> BTreeMap<String, serde_json::Value> {
    ok(serde_json::from_str(line))
}

/// Every file under `dir`, relative, with its contents (a rerun must leave them as they were).
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in ok(std::fs::read_dir(&d)) {
            let p = ok(e).path();
            if p.is_dir() && !p.is_symlink() {
                stack.push(p);
            } else {
                let rel = p
                    .strip_prefix(dir)
                    .map(|r| r.display().to_string())
                    .unwrap_or_default();
                out.insert(rel, std::fs::read(&p).unwrap_or_default());
            }
        }
    }
    out
}

#[test]
fn preflight_names_everything_missing_in_one_line_and_writes_nothing() {
    let m = Machine::new("ao1-preflight-compose");
    m.set("docker_version", "20.10.24\n");
    m.set("busy_ports", "8470 8471 8473");
    m.set("df_avail", "1000");
    ok(std::fs::write(
        m.stub.join("proc/meminfo"),
        "MemTotal:        2000000 kB\n",
    ));
    let o = m.install(&["--form", "compose"]);
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    let dir = m.dir().display().to_string();
    assert_eq!(
        stderr(&o).trim_end(),
        format!(
            "missing: docker>=24 | port 8470 in use | port 8471 in use | port 8473 in use | 10 GB free disk in {dir} | 4 GB memory"
        )
    );
    assert!(!m.dir().exists());
    // The free disk is that of the nearest existing parent of a missing --dir.
    assert!(m.log("df.log").contains(&m.home.display().to_string()));
}

#[test]
fn the_binary_form_is_refused_and_a_machine_without_docker_is_asked_for_it() {
    let m = Machine::new("ao1-no-binary");
    for args in [
        &["--form", "binary"][..],
        &["--form=binary"],
        &["--replace", "--form", "binary"],
    ] {
        let o = m.install(args);
        assert_eq!(code(&o), 64, "{args:?}: {}", stderr(&o));
        assert_eq!(
            stderr(&o).trim_end(),
            "the binary form is not in this release: install Docker 24 or later with Docker Compose 2, then run \
             install.sh without --form"
        );
        assert_eq!(stdout(&o), "");
    }
    // No Docker at all: the one form there is, and preflight names what is missing.
    ok(std::fs::remove_file(m.bin.join("docker")));
    let o = m.install(&[]);
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    assert!(stdout(&o).contains("form: compose"), "{}", stdout(&o));
    assert_eq!(stderr(&o).trim_end(), "missing: docker>=24");
    assert!(!m.dir().exists());
}

#[test]
fn an_old_docker_stops_at_preflight() {
    let m = Machine::new("ao1-old-docker");
    m.set("docker_version", "23.0.6\n");
    let o = m.install(&[]);
    assert_eq!(code(&o), 2);
    assert!(stdout(&o).contains("form: compose"));
    assert_eq!(stderr(&o).trim_end(), "missing: docker>=24");
}

#[test]
fn a_fresh_compose_install_starts_inits_without_a_link_and_ends_with_the_json_line() {
    let m = Machine::new("ao1-fresh");
    let o = m.install(&[]);
    assert_eq!(code(&o), 0, "{}\n{}", stdout(&o), stderr(&o));
    // C-3: without cosign the installer says the signature was not checked.
    assert!(
        stdout(&o).contains("signature: compose.yml NOT checked: cosign is not installed"),
        "{}",
        stdout(&o)
    );
    let line = json(&last_line(&o));
    assert_eq!(line["ready"], true);
    assert_eq!(line["setup"], "pending");
    assert_eq!(line["form"], "compose");
    assert!(!line.contains_key("reasons"));
    let dir = m.dir();
    // Everything is in --dir; nothing else was written to the home.
    let home: Vec<_> = ok(std::fs::read_dir(&m.home))
        .map(|e| ok(e).file_name())
        .collect();
    assert_eq!(home, [std::ffi::OsString::from("krishiv")]);
    assert_eq!(
        read(&dir.join("compose.yml")),
        read(&m.stub.join("www/compose.yml"))
    );
    assert!(!dir.join(".download").exists());
    let marker = read(&dir.join(".install.json"));
    assert_eq!(
        marker.trim_end(),
        r#"{"version":"0.1.0","form":"compose","compose_project":"krishiv","init":"done"}"#
    );
    let docker = m.log("docker.log");
    assert!(docker.contains(" up -d --wait --quiet-pull"), "{docker}");
    assert!(
        docker.contains("exec -T platformd platformd init --no-link"),
        "{docker}"
    );
    assert!(
        !docker.contains("--print-link"),
        "no link is made at install (I4, I11)"
    );
    let printed = format!("{}{}", stdout(&o), stderr(&o));
    for name in [
        "postgres_password",
        "database_owner_url",
        "database_app_url",
        "database_xorg_url",
        "database_position_url",
        "database_housekeeping_url",
        "minio_user",
        "minio_password",
        "object_store",
    ] {
        let secret = read(&dir.join("secrets").join(name));
        assert!(!secret.is_empty(), "{name}");
        if name != "minio_user" {
            assert!(!printed.contains(&secret), "{name} was printed");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = ok(std::fs::metadata(dir.join("secrets").join(name)))
                .permissions()
                .mode();
            // Readable by the containers' user; the folder (below) keeps everyone else out.
            // Postgres reads its own as root.
            let want = if name == "postgres_password" {
                0o600
            } else {
                0o644
            };
            assert_eq!(mode & 0o777, want, "{name}");
        }
    }
    let pg = read(&dir.join("secrets/postgres_password"));
    assert_eq!(pg.len(), 48);
    // One URL and one password for each database role; no URL holds the admin's. The SQL that Postgres gets makes
    // the roles and sets exactly those passwords, before the first full start.
    let sql = read(&m.stub.join("psql.sql"));
    // No statement text reaches the server log before the plain passwords are sent.
    assert!(
        sql.starts_with(
            "SET log_statement = 'none';\nSET log_min_duration_statement = -1;\n\
             SET log_min_error_statement = 'panic';\nSET log_min_duration_sample = -1;\n\
             SET log_transaction_sample_rate = 0;\n"
        ),
        "{sql}"
    );
    assert!(
        sql.contains(read(&root().join(ROLES_SQL)).trim_end()),
        "{sql}"
    );
    let mut passwords = vec![pg];
    for role in ["owner", "app", "xorg", "position", "housekeeping"] {
        let url = read(&dir.join(format!("secrets/database_{role}_url")));
        let password = url
            .strip_prefix(&format!("postgres://krishiv_platform_{role}:"))
            .and_then(|u| u.strip_suffix("@postgres:5432/krishiv"))
            .unwrap_or_default()
            .to_owned();
        assert_eq!(password.len(), 48, "{role}");
        assert!(
            sql.contains(&format!(
                "ALTER ROLE krishiv_platform_{role} PASSWORD '{password}';"
            )),
            "{role}"
        );
        assert!(!docker.contains(&password) && !printed.contains(&password));
        passwords.push(password);
    }
    passwords.sort_unstable();
    passwords.dedup();
    assert_eq!(passwords.len(), 6, "every password is its own");
    assert!(sql.contains("ALTER DATABASE krishiv OWNER TO krishiv_platform_owner;"));
    let first = docker.find(" up -d --wait --quiet-pull postgres");
    let roles = docker.find(" exec -T postgres psql ");
    // One transaction that stops at the first error: without ON_ERROR_STOP psql exits 0 after a failed statement.
    assert!(
        docker.contains(" exec -T postgres psql -q -1 -v ON_ERROR_STOP=1 -U krishiv -d krishiv\n"),
        "{docker}"
    );
    let migrate = docker.find(" run --rm --no-deps -T migrate\n");
    let full = docker.find(" up -d --wait --quiet-pull\n");
    assert!(
        first.is_some() && first < roles && roles < migrate && migrate < full,
        "{docker}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            ok(std::fs::metadata(&dir)).permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            ok(std::fs::metadata(dir.join("krishiv")))
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    // The installed host CLI is the template's, byte for byte; `<dir>/krishiv` points to it.
    assert_eq!(
        read(&dir.join("bin/krishiv-host")),
        read(&root().join(HOST_CLI))
    );
    let pointed = m.run(&dir.join("krishiv"), &["status", "--json"], &[]);
    assert_eq!(code(&pointed), 0, "{}", stderr(&pointed));
    assert_eq!(json(stdout(&pointed).trim_end())["ready"], true);
}

#[test]
fn a_second_run_changes_nothing_and_prints_the_json_line() {
    let m = Machine::new("ao1-rerun");
    let first = m.install(&[]);
    assert_eq!(code(&first), 0, "{}", stderr(&first));
    let before = snapshot(&m.dir());
    ok(std::fs::remove_file(m.stub.join("docker.log")));
    let _ = std::fs::remove_file(m.stub.join("curl.log"));
    let o = m.install(&[]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_eq!(last_line(&o), last_line(&first));
    assert_eq!(snapshot(&m.dir()), before);
    let docker = m.log("docker.log");
    assert!(
        !docker.contains(" up ") && !docker.contains("init"),
        "{docker}"
    );
    assert!(m.log("curl.log").is_empty());
}

#[test]
fn an_install_this_run_does_not_own_exits_3_with_the_message() {
    let want = |m: &Machine| {
        format!(
            "an install exists at {}: rerun with --reuse to keep it and its data, or --replace to delete it and its data",
            m.dir().display()
        )
    };
    // Another version.
    let m = Machine::new("ao1-exists-version");
    assert_eq!(code(&m.install(&[])), 0);
    let marker = m.dir().join(".install.json");
    ok(std::fs::write(
        &marker,
        read(&marker).replace("0.1.0", "0.0.9"),
    ));
    let o = m.install(&[]);
    assert_eq!((code(&o), stderr(&o).trim_end().to_owned()), (3, want(&m)));
    drop(m);
    // The same version, unhealthy.
    let m = Machine::new("ao1-exists-unhealthy");
    assert_eq!(code(&m.install(&[])), 0);
    ok(std::fs::remove_file(m.stub.join("ready")));
    let o = m.install(&[]);
    assert_eq!((code(&o), stderr(&o).trim_end().to_owned()), (3, want(&m)));
    drop(m);
    // A non-empty --dir without the marker.
    let m = Machine::new("ao1-exists-dir");
    ok(std::fs::create_dir_all(m.dir()));
    ok(std::fs::write(m.dir().join("notes.txt"), "mine"));
    let o = m.install(&[]);
    assert_eq!((code(&o), stderr(&o).trim_end().to_owned()), (3, want(&m)));
    drop(m);
    // A `krishiv` compose project without the marker; an empty --dir is still a fresh install otherwise.
    let m = Machine::new("ao1-exists-project");
    ok(std::fs::create_dir_all(m.dir()));
    m.set("project_objects", "krishiv_krishiv-postgres\n");
    let o = m.install(&[]);
    assert_eq!((code(&o), stderr(&o).trim_end().to_owned()), (3, want(&m)));
    assert!(!m.has("up"));
    // Started from another folder: the message names that folder, whose data --replace would delete.
    m.set("project_dir", "/srv/other\n");
    let o = m.install(&[]);
    assert_eq!(
        stderr(&o).trim_end(),
        "an install exists at /srv/other (compose project krishiv): rerun with --reuse to keep it and its data, \
         or --replace to delete it and its data"
    );
}

#[test]
fn a_compose_file_that_does_not_match_the_manifest_is_never_used() {
    let m = Machine::new("ao1-checksum");
    let served = m.stub.join("www/compose.yml");
    ok(std::fs::copy(&served, m.base.join("good-compose.yml")));
    ok(std::fs::write(
        &served,
        format!("{}# changed\n", read(&served)),
    ));
    let o = m.install(&[]);
    assert_eq!(code(&o), 1);
    assert!(
        stderr(&o).starts_with("checksum mismatch: compose.yml"),
        "{}",
        stderr(&o)
    );
    // The run made --dir, so it removed it: the rerun is a fresh install.
    assert!(!m.dir().exists());
    assert!(!m.has("up"));
    ok(std::fs::copy(m.base.join("good-compose.yml"), &served));
    let o = m.install(&[]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
}

#[test]
fn a_local_compose_file_is_checked_like_a_download_and_nothing_is_fetched() {
    let m = Machine::new("r8-local-compose");
    let served = m.stub.join("www/compose.yml");
    let local = m.base.join("bundle/compose.yml");
    ok(std::fs::create_dir_all(m.base.join("bundle")));
    ok(std::fs::rename(&served, &local));
    let file = local.display().to_string();
    let env = [("KRISHIV_INSTALL_COMPOSE_FILE", file.as_str())];

    // A relative path and --reuse are refused before anything else (usage).
    let o = m.run(
        &m.install,
        &[],
        &[("KRISHIV_INSTALL_COMPOSE_FILE", "bundle/compose.yml")],
    );
    assert_eq!(code(&o), 64, "{}", stderr(&o));
    assert!(
        stderr(&o).contains("must be an absolute path"),
        "{}",
        stderr(&o)
    );
    let o = m.run(&m.install, &["--reuse"], &env);
    assert_eq!(code(&o), 64, "{}", stderr(&o));
    assert!(stderr(&o).contains("not --reuse"), "{}", stderr(&o));
    assert!(!m.dir().exists());

    // A file that is not the manifest's is never used; the run removes the --dir it made.
    let good = read(&local);
    ok(std::fs::write(&local, format!("{good}# changed\n")));
    let o = m.run(&m.install, &[], &env);
    assert_eq!(code(&o), 1);
    assert!(
        stderr(&o).starts_with("checksum mismatch: compose.yml"),
        "{}",
        stderr(&o)
    );
    assert!(!m.dir().exists());
    assert!(!m.has("up"));

    // The manifest's file installs, with no download at all (the served copy is gone).
    ok(std::fs::write(&local, &good));
    let o = m.run(&m.install, &[], &env);
    assert_eq!(code(&o), 0, "{}\n{}", stdout(&o), stderr(&o));
    assert!(
        stdout(&o).contains(&format!("fetch: compose.yml from {file} (sha256 ok)")),
        "{}",
        stdout(&o)
    );
    // No bundle beside the file: the log says the signature was not checked.
    assert!(
        stdout(&o).contains("signature: compose.yml not checked"),
        "{}",
        stdout(&o)
    );
    assert_eq!(read(&m.dir().join("compose.yml")), good);
    assert!(
        !m.log("curl.log").contains("compose.yml"),
        "{}",
        m.log("curl.log")
    );
    assert_eq!(json(&last_line(&o))["ready"], true);
}

#[test]
fn a_failed_fetch_leaves_an_empty_dir_empty_and_a_rerun_installs() {
    let m = Machine::new("ao1-fetch-fails");
    ok(std::fs::create_dir_all(m.dir()));
    let served = m.stub.join("www/compose.yml");
    ok(std::fs::rename(&served, m.base.join("kept.yml")));
    let o = m.install(&[]);
    assert_eq!(code(&o), 1);
    assert!(stderr(&o).starts_with("fetch failed: https://example.invalid/0.1.0/compose.yml"));
    assert!(snapshot(&m.dir()).is_empty() && m.dir().is_dir());
    ok(std::fs::rename(m.base.join("kept.yml"), &served));
    assert_eq!(code(&m.install(&[])), 0);
}

#[test]
fn replace_refuses_without_a_terminal_and_deletes_nothing() {
    let m = Machine::new("ao1-replace-notty");
    assert_eq!(code(&m.install(&[])), 0);
    let before = snapshot(&m.dir());
    let o = m.install(&["--replace"]);
    assert_eq!(code(&o), 3, "{}", stderr(&o));
    assert!(stderr(&o).starts_with("--replace needs a terminal to confirm: nothing was deleted"));
    assert_eq!(snapshot(&m.dir()), before);
    assert!(!m.has("down"));
}

#[test]
fn reuse_does_not_start_an_install_in_the_middle_of_a_restore() {
    let m = Machine::new("ao1-reuse-restore");
    assert_eq!(code(&m.install(&[])), 0);
    let restore = m.dir().join(".restore");
    let begun = "backup=b\nnew=n\nold=o\nkit=k\n";
    ok(std::fs::write(&restore, begun));
    ok(std::fs::remove_file(m.stub.join("docker.log")));
    let o = m.install(&["--reuse"]);
    assert_eq!(code(&o), 3, "{}", stderr(&o));
    assert!(
        stderr(&o).contains("a restore of it is not finished"),
        "{}",
        stderr(&o)
    );
    let started = std::fs::read_to_string(m.stub.join("docker.log")).unwrap_or_default();
    assert!(!started.contains(" up -d"), "{started}");

    // The data is back and only the release is left: the install may start.
    ok(std::fs::write(&restore, format!("{begun}step=held\n")));
    let o = m.install(&["--reuse"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
}

#[test]
fn reuse_keeps_the_secrets_and_data_and_runs_no_second_init() {
    let m = Machine::new("ao1-reuse");
    assert_eq!(code(&m.install(&[])), 0);
    let pg = read(&m.dir().join("secrets/postgres_password"));
    ok(std::fs::remove_file(m.stub.join("ready")));
    ok(std::fs::remove_file(m.stub.join("inited")));
    ok(std::fs::remove_file(m.stub.join("docker.log")));
    ok(std::fs::remove_file(m.stub.join("migrated")));
    m.set("busy_ports", "8470 8471 8473");
    let folders = [m.dir(), m.dir().join("secrets")];
    #[cfg(unix)]
    for d in &folders {
        use std::os::unix::fs::PermissionsExt as _;
        ok(std::fs::set_permissions(
            d,
            std::fs::Permissions::from_mode(0o755),
        ));
    }
    let o = m.install(&["--reuse"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    // The folders keep the secret files from the machine's other users: opened ones are closed again.
    #[cfg(unix)]
    for d in &folders {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(ok(std::fs::metadata(d)).permissions().mode() & 0o777, 0o700);
    }
    // Init is done, so no roles; but every start migrates before platformd starts.
    let docker = m.log("docker.log");
    let first = docker.find(" up -d --wait --quiet-pull postgres\n");
    let migrate = docker.find(" run --rm --no-deps -T migrate\n");
    let full = docker.find(" up -d --wait --quiet-pull\n");
    assert!(
        first.is_some() && first < migrate && migrate < full,
        "{docker}"
    );
    assert!(m.stub.join("migrated").exists());
    assert!(!docker.contains(" psql "), "{docker}");
    assert_eq!(read(&m.dir().join("secrets/postgres_password")), pg);
    assert_eq!(json(&last_line(&o))["ready"], true);
    assert!(!m.has("inited") && !m.has("down"));
    // Stopped, with another process on 8471: the ports are checked again (T7).
    ok(std::fs::remove_file(m.stub.join("running")));
    m.set("busy_ports", "8471");
    let o = m.install(&["--reuse"]);
    assert_eq!(
        (code(&o), stderr(&o).trim_end()),
        (2, "missing: port 8471 in use")
    );
}

#[test]
fn reuse_needs_the_marker_and_this_version_and_changes_no_file() {
    // A folder this script did not make.
    let m = Machine::new("ao1-reuse-foreign");
    ok(std::fs::create_dir_all(m.dir().join(".download")));
    ok(std::fs::write(m.dir().join("compose.yml"), "mine"));
    ok(std::fs::write(m.dir().join(".download/keep"), "mine"));
    let before = snapshot(&m.dir());
    let o = m.install(&["--reuse"]);
    assert_eq!(code(&o), 3, "{}", stderr(&o));
    assert!(
        stderr(&o).contains("has no .install.json"),
        "{}",
        stderr(&o)
    );
    assert_eq!(snapshot(&m.dir()), before);
    assert!(!m.has("up"));
    drop(m);
    // Another version: no fetch, no rewrite, both versions named.
    let m = Machine::new("ao1-reuse-version");
    assert_eq!(code(&m.install(&[])), 0);
    let marker = m.dir().join(".install.json");
    ok(std::fs::write(
        &marker,
        read(&marker).replace("0.1.0", "0.0.9"),
    ));
    let before = snapshot(&m.dir());
    let _ = std::fs::remove_file(m.stub.join("curl.log"));
    let o = m.install(&["--reuse"]);
    assert_eq!(code(&o), 3);
    assert!(
        stderr(&o).contains("it is version 0.0.9 and this script installs 0.1.0"),
        "{}",
        stderr(&o)
    );
    assert_eq!(snapshot(&m.dir()), before);
    assert!(m.log("curl.log").is_empty());
}

#[test]
fn an_install_stopped_before_init_gets_init_once_on_reuse() {
    let m = Machine::new("ao1-reuse-init");
    m.set("up_fails", "");
    let o = m.install(&[]);
    assert_eq!(code(&o), 1);
    assert!(stderr(&o).starts_with("start failed"));
    let marker = m.dir().join(".install.json");
    assert!(!read(&marker).contains("init"));
    ok(std::fs::remove_file(m.stub.join("up_fails")));
    let o = m.install(&["--reuse"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(m.has("inited"));
    assert!(read(&marker).contains(r#""init":"done""#));
    ok(std::fs::remove_file(m.stub.join("inited")));
    assert_eq!(code(&m.install(&["--reuse"])), 0);
    assert!(!m.has("inited"));
}

/// The pseudo-terminal's output (stdout and stderr together, CR LF lines).
fn tty_text(o: &Output) -> String {
    stdout(o).replace('\r', "")
}

#[test]
fn replace_with_yes_deletes_the_install_and_its_project_then_installs_fresh() {
    let m = Machine::new("ao1-replace-yes");
    assert_eq!(code(&m.install(&[])), 0);
    let pg = read(&m.dir().join("secrets/postgres_password"));
    m.set("project_objects", "krishiv_krishiv-postgres\n");
    let o = m.install_tty(&["--replace"], "yes\n");
    let text = tty_text(&o);
    assert_eq!(code(&o), 0, "{text}");
    assert!(text.contains(&format!(
        "type yes to delete the install at {} and its data:",
        m.dir().display()
    )));
    assert!(text.contains("replace: old install deleted"));
    let compose = m.dir().join("compose.yml").display().to_string();
    assert!(
        m.log("docker.log")
            .lines()
            .any(|l| l.contains(&compose) && l.ends_with("down -v --remove-orphans"))
    );
    assert!(!m.has("project_objects"));
    assert_ne!(read(&m.dir().join("secrets/postgres_password")), pg);
    assert!(read(&m.dir().join(".install.json")).contains(r#""init":"done""#));
}

#[test]
fn replace_deletes_nothing_on_another_answer_or_a_failed_teardown() {
    let m = Machine::new("ao1-replace-no");
    assert_eq!(code(&m.install(&[])), 0);
    let before = snapshot(&m.dir());
    let o = m.install_tty(&["--replace"], "y\n");
    assert_eq!(code(&o), 3, "{}", tty_text(&o));
    assert!(tty_text(&o).contains("not replaced: nothing was deleted"));
    assert_eq!(snapshot(&m.dir()), before);
    assert!(!m.has("down"));
    // The daemon refuses: the project is still there, so the folder and its passwords stay.
    m.set("project_objects", "krishiv_krishiv-postgres\n");
    m.set("down_fails", "");
    let o = m.install_tty(&["--replace"], "yes\n");
    assert_eq!(code(&o), 1, "{}", tty_text(&o));
    assert!(
        tty_text(&o)
            .contains("replace failed: compose project krishiv still has containers or volumes")
    );
    assert_eq!(snapshot(&m.dir()), before);
}

#[test]
fn a_failed_role_setup_starts_nothing_else_and_is_done_again_on_reuse() {
    let m = Machine::new("ao1-roles-fail");
    m.set("psql_fails", "");
    let o = m.install(&[]);
    assert_eq!(
        (code(&o), stderr(&o).trim_end()),
        (1, "start failed: the database roles could not be made")
    );
    assert!(!m.log("docker.log").contains(" up -d --wait --quiet-pull\n"));
    assert!(!m.has("inited"));
    let sql = read(&m.stub.join("psql.sql"));
    ok(std::fs::remove_file(m.stub.join("psql_fails")));
    let o = m.install(&["--reuse"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    // The same passwords, and not once more when init is done.
    assert_eq!(read(&m.stub.join("psql.sql")), sql);
    ok(std::fs::remove_file(m.stub.join("psql.sql")));
    assert_eq!(code(&m.install(&["--reuse"])), 0);
    assert!(!m.has("psql.sql"));
    // A secret the compose file mounts is missing: named, not started.
    ok(std::fs::remove_file(
        m.dir().join("secrets/database_position_url"),
    ));
    let o = m.install(&["--reuse"]);
    assert_eq!(code(&o), 1);
    assert!(
        stderr(&o).contains("missing secrets/database_position_url"),
        "{}",
        stderr(&o)
    );
}

/// The role's file is the person's to change: written once, readable by the role's user, kept on `--reuse`.
#[test]
fn the_external_roles_file_is_written_once_and_named_when_it_is_gone() {
    use std::os::unix::fs::PermissionsExt as _;
    let m = Machine::new("external-toml");
    assert_eq!(code(&m.install(&[])), 0);
    let file = m.dir().join("external.toml");
    assert_eq!(
        ok(std::fs::metadata(&file)).permissions().mode() & 0o777,
        0o644
    );
    let changed = read(&file).replace("egress_deny = []", "egress_deny = [\"10.0.0.0/8\"]");
    ok(std::fs::write(&file, &changed));
    assert_eq!(code(&m.install(&["--reuse"])), 0);
    assert_eq!(read(&file), changed);
    ok(std::fs::remove_file(&file));
    let o = m.install(&["--reuse"]);
    assert_eq!(code(&o), 1);
    assert!(
        stderr(&o).contains("missing external.toml"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn a_rerun_after_a_failed_init_is_not_already_installed() {
    let m = Machine::new("ao1-init-fails");
    m.set("init_no_link_fails", "");
    let o = m.install(&[]);
    assert_eq!(
        (code(&o), stderr(&o).trim_end()),
        (1, "init failed: platformd init --no-link")
    );
    let marker = m.dir().join(".install.json");
    assert!(!read(&marker).contains("init"));
    ok(std::fs::remove_file(m.stub.join("init_no_link_fails")));
    // The services are healthy, but init has not run: no no-op, exit 3 names --reuse.
    let o = m.install(&[]);
    assert_eq!(code(&o), 3, "{}", stderr(&o));
    assert!(!stdout(&o).contains("already installed"));
    assert!(stderr(&o).contains("rerun with --reuse"), "{}", stderr(&o));
    assert_eq!(code(&m.install(&["--reuse"])), 0);
    assert!(m.has("inited") && read(&marker).contains(r#""init":"done""#));
    let o = m.install(&[]);
    assert_eq!(code(&o), 0);
    assert!(stdout(&o).contains("already installed, nothing changed"));
}

#[test]
fn replace_deletes_nothing_when_docker_does_not_answer() {
    let m = Machine::new("ao1-replace-docker-down");
    assert_eq!(code(&m.install(&[])), 0);
    let before = snapshot(&m.dir());
    m.set("docker_down", "");
    let o = m.install_tty(&["--replace"], "yes\n");
    let text = tty_text(&o);
    assert_eq!(code(&o), 2, "{text}");
    assert!(text.contains("missing: docker>=24"), "{text}");
    assert!(!text.contains("old install deleted"));
    assert_eq!(snapshot(&m.dir()), before);
}

#[test]
fn replace_of_a_project_from_another_folder_deletes_that_folder_only_with_its_marker() {
    // Another folder this script made: it goes with the project, and the install lands in --dir.
    let m = Machine::new("ao1-replace-other");
    let other = m.base.join("other");
    ok(std::fs::create_dir_all(&other));
    ok(std::fs::write(
        other.join(".install.json"),
        r#"{"version":"0.1.0","form":"compose","compose_project":"krishiv","init":"done"}"#,
    ));
    ok(std::fs::write(other.join("compose.yml"), "old"));
    m.set("project_objects", "krishiv_krishiv-postgres\n");
    m.set("project_dir", &format!("{}\n", other.display()));
    let o = m.install_tty(&["--replace"], "yes\n");
    let text = tty_text(&o);
    assert_eq!(code(&o), 0, "{text}");
    assert!(text.contains(&format!(
        "type yes to delete the install at {} (compose project krishiv) and its data:",
        other.display()
    )));
    // No compose file in --dir: the project is taken down by name from a neutral folder.
    assert!(
        m.log("docker.log")
            .lines()
            .any(|l| l == "compose -p krishiv down -v --remove-orphans"),
        "{}",
        m.log("docker.log")
    );
    assert!(!other.exists());
    assert!(read(&m.dir().join(".install.json")).contains(r#""init":"done""#));
    drop(m);
    // A folder without the marker: only the project goes, and the prompt says the folder is kept.
    let m = Machine::new("ao1-replace-other-kept");
    let other = m.base.join("other");
    ok(std::fs::create_dir_all(&other));
    ok(std::fs::write(other.join("notes.txt"), "mine"));
    m.set("project_objects", "krishiv_krishiv-postgres\n");
    m.set("project_dir", &format!("{}\n", other.display()));
    let o = m.install_tty(&["--replace"], "yes\n");
    let text = tty_text(&o);
    assert_eq!(code(&o), 0, "{text}");
    assert!(text.contains(&format!(
        "type yes to delete compose project krishiv (its containers and volumes; started from {}, which is kept):",
        other.display()
    )), "{text}");
    assert_eq!(read(&other.join("notes.txt")), "mine");
    assert!(!m.has("project_objects"));
}

#[test]
fn replace_refuses_a_folder_it_did_not_make_and_home_before_asking() {
    let m = Machine::new("ao1-replace-foreign");
    ok(std::fs::create_dir_all(m.dir()));
    ok(std::fs::write(m.dir().join("notes.txt"), "mine"));
    let o = m.install_tty(&["--replace"], "yes\n");
    let text = tty_text(&o);
    assert_eq!(code(&o), 3, "{text}");
    assert!(
        text.contains("it has no .install.json; choose an empty --dir"),
        "{text}"
    );
    assert!(!text.contains("type yes"));
    assert_eq!(read(&m.dir().join("notes.txt")), "mine");
    // HOME itself, even with a marker and written with a trailing `/..`.
    ok(std::fs::write(
        m.home.join(".install.json"),
        r#"{"version":"0.1.0","form":"compose","compose_project":"krishiv"}"#,
    ));
    let dotted = format!("{}/..", m.dir().display());
    let o = m.install_tty(&["--replace", "--dir", &dotted], "yes\n");
    let text = tty_text(&o);
    assert_eq!(code(&o), 3, "{text}");
    assert!(
        text.contains(&format!("refusing to delete {}", m.home.display())),
        "{text}"
    );
    assert!(m.home.join(".install.json").exists() && m.dir().join("notes.txt").exists());
}

#[test]
fn status_says_not_ready_when_a_publish_line_is_not_loopback() {
    let m = Machine::new("ao1-status-publish");
    m.set("publish_host", "0.0.0.0");
    let o = m.cli(&["status", "--json"], &[]);
    assert_eq!(code(&o), 1);
    let line = json(stdout(&o).trim_end());
    assert_eq!(line["ready"], false);
    assert_eq!(
        line["reasons"],
        serde_json::json!(["public_port_not_loopback"])
    );
    let m = Machine::new("ao1-status-ok");
    let o = m.cli(&["status", "--json"], &[]);
    assert_eq!(code(&o), 0);
    assert_eq!(json(stdout(&o).trim_end())["ready"], true);
}

#[test]
fn status_answers_a_line_when_platformd_is_down() {
    let m = Machine::new("ao1-status-down");
    m.set("platformd_down", "");
    let o = m.cli(&["status", "--json"], &[]);
    assert_eq!(code(&o), 1);
    let line = json(stdout(&o).trim_end());
    assert_eq!(line["ready"], false);
    assert_eq!(line["version"], "0.1.0");
    assert_eq!(
        line["reasons"],
        serde_json::json!(["platformd_unreachable"])
    );
}

#[test]
fn admin_init_and_root_key_run_in_the_platformd_container_with_their_words() {
    // ux K1b: the console, the API's hints and the docs name `krishiv admin init`; in the compose form
    // <dir>/krishiv is this script, so it must answer those words too.
    let m = Machine::new("k1b-admin-init");
    let o = m.cli(&["admin", "init"], &[]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_eq!(stdout(&o), "http://localhost:8470/setup#t=ADMINLINK\n");
    let o = m.cli(&["admin", "init", "--recover", "--region", "eu one"], &[]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_eq!(
        m.log("init.log"),
        "admin init\nadmin init --recover --region eu one\n"
    );
    assert!(
        m.log("docker.log")
            .contains(" exec -T platformd platformd admin init --recover --region eu one"),
        "{}",
        m.log("docker.log")
    );
    let o = m.cli(
        &["admin", "root-key", "add", "/var/lib/krishiv/root 2"],
        &[],
    );
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(
        m.log("docker.log")
            .contains(" exec -T platformd platformd admin root-key add /var/lib/krishiv/root 2"),
        "{}",
        m.log("docker.log")
    );
    // The path reaches platformd as one word, spaces and all.
    assert!(
        m.log("root-key.args")
            .ends_with("\nadd\n/var/lib/krishiv/root 2\n"),
        "{}",
        m.log("root-key.args")
    );
    // `admin` alone, or before another word, is the usage line; nothing reaches platformd.
    for words in [&["admin"][..], &["admin", "serve"], &["admin", "--recover"]] {
        let m = Machine::new("k1b-admin-usage");
        let o = m.cli(words, &[]);
        assert_eq!(code(&o), 64, "{words:?}");
        assert!(
            stderr(&o).contains("admin init [--recover] [--print-link | --no-link]"),
            "{words:?}: {}",
            stderr(&o)
        );
        assert!(m.log("init.log").is_empty(), "{words:?}");
    }
}

const DISPLAY: (&str, &str) = ("DISPLAY", ":0");

/// stdout and stderr of a `setup --open` run: exactly one line, never the link.
fn one_line(o: &Output) -> String {
    let all = format!("{}{}", stdout(o), stderr(o));
    assert!(!all.contains("SECRETLINK"), "the link was printed: {all}");
    assert_eq!(all.lines().count(), 1, "{all}");
    all.trim_end().to_owned()
}

#[test]
fn setup_open_finds_no_browser_over_ssh_or_without_a_display_and_makes_no_link() {
    for (tag, env) in [
        (
            "ao1-open-ssh",
            vec![DISPLAY, ("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22")],
        ),
        ("ao1-open-tty", vec![DISPLAY, ("SSH_TTY", "/dev/pts/3")]),
        ("ao1-open-nodisplay", vec![]),
    ] {
        let m = Machine::new(tag);
        let o = m.cli(&["setup", "--open"], &env);
        assert_eq!(
            (code(&o), one_line(&o)),
            (4, "no browser found".to_owned()),
            "{tag}"
        );
        assert!(!m.log("docker.log").contains("init"), "{tag}");
        assert!(m.log("opener.log").is_empty(), "{tag}");
    }
    // No opener on PATH.
    let m = Machine::new("ao1-open-noopener");
    ok(std::fs::remove_file(m.bin.join("xdg-open")));
    let o = m.cli(&["setup", "--open"], &[DISPLAY]);
    assert_eq!((code(&o), one_line(&o)), (4, "no browser found".to_owned()));
    assert!(!m.log("docker.log").contains("init"));
}

#[test]
fn setup_open_hands_the_link_to_the_opener_only() {
    let m = Machine::new("ao1-open-ok");
    let o = m.cli(
        &["setup", "--open"],
        &[DISPLAY, ("BROWSER", "w3m"), ("WAYLAND_DISPLAY", "")],
    );
    assert_eq!(
        (code(&o), one_line(&o)),
        (0, "opened setup page".to_owned())
    );
    assert_eq!(
        m.log("opener.log").trim_end(),
        "http://localhost:8470/setup#t=SECRETLINK|BROWSER="
    );
    assert_eq!(
        m.log("setsid.log").lines().collect::<Vec<_>>(),
        [
            "--wait true",
            "--wait xdg-open http://localhost:8470/setup#t=SECRETLINK"
        ]
    );
    // An opener that fails within the wait is no browser.
    let m = Machine::new("ao1-open-fails");
    m.set("opener_status", "3");
    let o = m.cli(&["setup", "--open"], &[("WAYLAND_DISPLAY", "wayland-0")]);
    assert_eq!((code(&o), one_line(&o)), (4, "no browser found".to_owned()));
}

#[test]
fn setup_open_runs_the_opener_directly_without_setsid_wait_and_never_kills_it() {
    let m = Machine::new("ao1-open-busybox");
    m.set("busybox_setsid", "");
    let o = m.cli(&["setup", "--open"], &[DISPLAY]);
    assert_eq!(
        (code(&o), one_line(&o)),
        (0, "opened setup page".to_owned())
    );
    assert_eq!(m.log("setsid.log").trim_end(), "--wait true");
    assert!(
        m.log("opener.log")
            .starts_with("http://localhost:8470/setup#t=SECRETLINK")
    );
    // A browser in the opener's foreground: still running after the wait, counted as opened, left running.
    let m = Machine::new("ao1-open-hangs");
    m.set("opener_hangs", "");
    let o = m.cli(&["setup", "--open"], &[DISPLAY]);
    assert_eq!(
        (code(&o), one_line(&o)),
        (0, "opened setup page".to_owned())
    );
    let pid = m.log("opener.pid").trim().to_owned();
    assert!(!pid.is_empty());
    let alive = ok(Command::new("kill").args(["-0", &pid]).status()).success();
    let _ = Command::new("kill").arg(&pid).status();
    assert!(alive, "the opener was killed");
}

#[test]
fn setup_open_reads_setup_first_and_again_when_init_refuses() {
    let m = Machine::new("ao1-open-done");
    m.set("setup", "done");
    let o = m.cli(&["setup", "--open"], &[DISPLAY]);
    assert_eq!(
        (code(&o), one_line(&o)),
        (0, "setup already done".to_owned())
    );
    assert!(!m.log("docker.log").contains("init"));
    // setup cannot be read: failed, before the browser check and init.
    let m = Machine::new("ao1-open-unreadable");
    m.set("platformd_down", "");
    let o = m.cli(&["setup", "--open"], &[DISPLAY]);
    assert_eq!((code(&o), one_line(&o)), (1, "setup failed".to_owned()));
    assert!(!m.log("docker.log").contains("init"));
    // init refuses and setup is still pending.
    let m = Machine::new("ao1-open-initfails");
    m.set("init_fails", "");
    let o = m.cli(&["setup", "--open"], &[DISPLAY]);
    assert_eq!((code(&o), one_line(&o)), (1, "setup failed".to_owned()));
    assert!(m.log("opener.log").is_empty());
    // init refuses because setup finished in between.
    let m = Machine::new("ao1-open-raced");
    m.set("init_fails", "");
    m.set("init_sets_done", "");
    let o = m.cli(&["setup", "--open"], &[DISPLAY]);
    assert_eq!(
        (code(&o), one_line(&o)),
        (0, "setup already done".to_owned())
    );
}

#[test]
fn setup_print_after_setup_says_done_and_makes_no_link() {
    let m = Machine::new("ao1-print-done");
    m.set("setup", "done");
    let o = m.cli(&["setup", "--print"], &[]);
    assert_eq!(
        (code(&o), one_line(&o)),
        (0, "setup already done".to_owned())
    );
    assert!(!m.log("docker.log").contains("init"));
}

#[test]
fn a_role_url_file_without_a_hex_password_stops_before_postgres_starts() {
    let m = Machine::new("ao1-bad-role-url");
    m.set("up_fails", "");
    assert_eq!(code(&m.install(&[])), 1);
    ok(std::fs::remove_file(m.stub.join("up_fails")));
    let url = m.dir().join("secrets/database_position_url");
    ok(std::fs::write(
        &url,
        "postgres://krishiv_platform_position@postgres:5432/krishiv\n",
    ));
    ok(std::fs::remove_file(m.stub.join("docker.log")));
    let o = m.install(&["--reuse"]);
    assert_eq!(code(&o), 1);
    assert!(
        stderr(&o).contains("database_position_url is not a role URL with a 48-digit hex password"),
        "{}",
        stderr(&o)
    );
    let docker = m.log("docker.log");
    assert!(!docker.contains(" exec -T postgres psql "), "{docker}");
    assert!(
        !docker.contains(" up -d --wait --quiet-pull postgres"),
        "{docker}"
    );
}

#[test]
fn a_failed_migration_stops_the_install_before_platformd_starts_and_reuse_migrates_again() {
    let m = Machine::new("ao1-migrate-fails");
    m.set("migrate_fails", "");
    let o = m.install(&[]);
    assert_eq!(code(&o), 1);
    assert!(
        stderr(&o).contains("start failed: platformd migrate"),
        "{}",
        stderr(&o)
    );
    // The migration's last lines say why, with the owner's URL cut out (`--rm` removes its log).
    assert!(
        stderr(&o).contains("migrate: error: relation \"x\" already exists"),
        "{}",
        stderr(&o)
    );
    assert!(
        stderr(&o).contains("migrate: connecting to <database URL>")
            && !stderr(&o).contains("OWNERSECRET"),
        "{}",
        stderr(&o)
    );
    // A libpq keyword string (`password=...`) is cut too.
    assert!(
        stderr(&o).contains("user=krishiv_platform_owner password=<cut> dbname=krishiv")
            && !stderr(&o).contains("KEYWORDSECRET"),
        "{}",
        stderr(&o)
    );
    let docker = m.log("docker.log");
    assert!(docker.contains(" exec -T postgres psql "), "{docker}");
    assert!(!docker.contains(" up -d --wait --quiet-pull\n"), "{docker}");
    assert!(!docker.contains("init"), "{docker}");
    ok(std::fs::remove_file(m.stub.join("migrate_fails")));
    ok(std::fs::remove_file(m.stub.join("docker.log")));
    let o = m.install(&["--reuse"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let docker = m.log("docker.log");
    let migrate = docker.find(" run --rm --no-deps -T migrate\n");
    let full = docker.find(" up -d --wait --quiet-pull\n");
    assert!(migrate.is_some() && migrate < full, "{docker}");
    assert!(m.stub.join("migrated").exists());
}

/// The files `backup init` needs in the install's folder.
fn with_secrets(m: &Machine) -> PathBuf {
    m.installed_cli();
    let secrets = m.dir().join("secrets");
    ok(std::fs::create_dir_all(&secrets));
    secrets
}

fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    ok(std::fs::metadata(p)).permissions().mode() & 0o777
}

#[test]
fn backup_init_writes_the_kit_once_and_the_workers_files_and_starts_the_worker() {
    let m = Machine::new("bkp-init");
    let secrets = with_secrets(&m);
    let kit = m.base.join("the kit.txt");
    let path = kit.display().to_string();
    let o = m.cli(&["backup", "init", &path], &[]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_eq!(read(&kit), "kit line 1\nkit line 2\n");
    assert_eq!(mode(&kit), 0o600);
    assert_eq!(read(&secrets.join("backup_worker_key")), "WORKERKEY");
    let said = stdout(&o);
    assert!(
        said.contains("cannot check that you moved it") && said.contains("backup worker started"),
        "{said}"
    );
    assert!(!format!("{said}{}", stderr(&o)).contains("WORKERKEY"));
    assert!(!said.contains("kit line"), "{said}");

    // The role gets its login with the password of the URL file; neither is in an argument.
    let url = read(&secrets.join("database_backup_url"));
    let password = url
        .strip_prefix("postgres://krishiv_platform_backup:")
        .and_then(|rest| rest.strip_suffix("@postgres:5432/krishiv"))
        .unwrap_or_else(|| unreachable!("{url}"));
    assert_eq!(password.len(), 48);
    let sql = m.log("psql.sql");
    assert!(sql.starts_with("SET log_statement = 'none';\n"), "{sql}");
    assert!(
        sql.ends_with(&format!(
            "SELECT 1; -- the roles\nALTER ROLE krishiv_platform_backup LOGIN PASSWORD '{password}';\n"
        )),
        "{sql}"
    );
    let docker = m.log("docker.log");
    assert!(
        !docker.contains(password) && !docker.contains("WORKERKEY"),
        "{docker}"
    );
    assert!(
        docker.contains(
            " --profile backup up -d --no-deps --quiet-pull --force-recreate backup-worker"
        ),
        "{docker}"
    );

    // A second one is refused before anything is touched; --replace keeps the password and takes a new file.
    let before = snapshot(&secrets);
    let other = m.base.join("other").display().to_string();
    let o = m.cli(&["backup", "init", &other], &[]);
    assert_eq!(code(&o), 1);
    assert!(stderr(&o).contains("--replace"), "{}", stderr(&o));
    assert!(!Path::new(&other).exists());
    let o = m.cli(&["backup", "init", "--replace", &path], &[]);
    assert_eq!(code(&o), 1, "a kit is never written over");
    assert!(stderr(&o).contains("exists; name a new file"));
    assert_eq!(m.log("docker.log"), docker);
    let o = m.cli(&["backup", "init", "--replace", &other], &[]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_eq!(snapshot(&secrets), before);
    let docker = m.log("docker.log");
    assert!(docker.contains(" stop backup-worker"), "{docker}");
    assert!(
        docker.contains(" exec -T platformd platformd backup init --replace"),
        "{docker}"
    );
}

#[test]
fn a_backup_init_that_fails_leaves_no_kit_and_no_worker_key() {
    for (fails, says) in [
        ("psql_fails", "the backup role could not be made"),
        ("backup_init_fails", "refused, and why"),
    ] {
        let m = Machine::new("bkp-init-fails");
        let secrets = with_secrets(&m);
        m.set(fails, "");
        let kit = m.base.join("kit");
        let o = m.cli(&["backup", "init", &kit.display().to_string()], &[]);
        assert_eq!(code(&o), 1, "{fails}");
        assert!(stderr(&o).contains(says), "{fails}: {}", stderr(&o));
        assert!(!kit.exists(), "{fails}");
        assert!(!secrets.join("backup_worker_key").exists(), "{fails}");
        assert!(!m.log("docker.log").contains(" up "), "{fails}");
    }
}

#[test]
fn backup_kit_makes_a_new_file_from_the_old_one() {
    let m = Machine::new("bkp-kit");
    let old = m.base.join("old");
    let new = m.base.join("new");
    ok(std::fs::write(&old, "old kit"));
    let args = [
        "backup",
        "kit",
        &old.display().to_string(),
        &new.display().to_string(),
    ];
    m.set("backup_kit_fails", "");
    let o = m.cli(&args, &[]);
    assert_eq!(code(&o), 1);
    assert!(stderr(&o).contains("another install"), "{}", stderr(&o));
    assert!(!new.exists());
    ok(std::fs::remove_file(m.stub.join("backup_kit_fails")));
    let o = m.cli(&args, &[]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_eq!(read(&new), "new of: old kit\n");
    assert_eq!(mode(&new), 0o600);
    let o = m.cli(&args, &[]);
    assert_eq!(code(&o), 1, "a kit is never written over");
    for words in [
        &["backup"][..],
        &["backup", "init"],
        &["backup", "init", "--replace"],
        &["backup", "kit", "one"],
        &["backup", "init", "--other", "kit"],
    ] {
        assert_eq!(code(&m.cli(words, &[])), 64, "{words:?}");
    }
}

#[test]
fn start_and_stop_take_the_worker_along_only_when_backups_are_set_up() {
    let m = Machine::new("bkp-start");
    let secrets = with_secrets(&m);
    assert_eq!(code(&m.cli(&["start"], &[])), 0);
    assert!(!m.log("docker.log").contains(" --profile backup"));
    ok(std::fs::write(secrets.join("backup_worker_key"), "k"));
    assert_eq!(code(&m.cli(&["start"], &[])), 0);
    assert!(
        m.log("docker.log")
            .contains(" --profile backup up -d --no-deps --quiet-pull backup-worker")
    );
    // Without its worker the install is up all the same, and the person is told.
    m.set("worker_fails", "");
    let o = m.cli(&["start"], &[]);
    assert_eq!((code(&o), stdout(&o).as_str()), (0, "started\n"));
    assert!(stderr(&o).contains("no backups are made"), "{}", stderr(&o));
    assert_eq!(code(&m.cli(&["stop"], &[])), 0);
    assert!(m.log("docker.log").contains(" --profile backup stop"));
}

/// The backup worker alone holds the backup role's URL and the key; it has no port, and starts only by its profile.
#[test]
fn only_the_backup_worker_holds_the_backup_roles_url() {
    let b = render_repo(&release(&digest('e')));
    let worker = compose_service(&b.compose, "backup-worker").join("\n");
    for want in [
        "command: [\"backup-worker\"]",
        "profiles: [\"backup\"]",
        "- database_backup_url",
        "- backup_worker_key",
        // What it remembers of the schedule is out of the reach of the service that can change the schedule.
        "    volumes:\n      - krishiv-backup-worker:/var/lib/krishiv\n    secrets:",
    ] {
        assert!(worker.contains(want), "{want} not in {worker}");
    }
    for never in ["ports:", "_APP_URL", "OWNER_URL", "krishiv-platformd"] {
        assert!(!worker.contains(never), "{never} in {worker}");
    }
    for other in ["platformd", "external", "migrate", "postgres", "minio"] {
        let service = compose_service(&b.compose, other).join("\n");
        assert!(
            ["backup_url", "backup_worker_key", "krishiv-backup-worker"]
                .iter()
                .all(|own| !service.contains(own)),
            "{other}: {service}"
        );
    }
}

/// The service that connects to an address a person typed has nothing of the platform but the socket.
#[test]
fn the_external_role_is_apart_from_the_other_services() {
    let b = render_repo(&release(&digest('e')));
    let role = compose_service(&b.compose, "external").join("\n");
    for want in [
        "user: \"65531:65532\"",
        "read_only: true",
        "cap_drop: [ALL]",
        "security_opt: [\"no-new-privileges:true\"]",
        "networks: [external]",
        "source: krishiv-programs",
        "source: ./external.toml",
    ] {
        assert!(role.contains(want), "{want} not in {role}");
    }
    for never in [
        "secrets:",
        "ports:",
        "environment:",
        "/var/lib/krishiv",
        "/run/secrets",
        "privileged:",
        "extra_hosts:",
    ] {
        assert!(!role.contains(never), "{never} in {role}");
    }
    assert_eq!(role.matches("source: ").count(), 2, "{role}");
    for other in [
        "platformd",
        "migrate",
        "restore",
        "backup-worker",
        "postgres",
        "minio",
    ] {
        let service = compose_service(&b.compose, other).join("\n");
        assert!(!service.contains("networks:"), "{other}: {service}");
        assert!(!service.contains("user: \"65531"), "{other}: {service}");
        assert_eq!(
            service.contains("krishiv-programs:"),
            other == "platformd",
            "{other}: {service}"
        );
    }
}

#[path = "install_bundle_restore_tests.rs"]
mod restore;
