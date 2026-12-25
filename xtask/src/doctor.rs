// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `cargo xtask doctor`: checks what a development machine needs for this repository (CONTRIBUTING.md, "Set up and
//! build") and names the fix for each problem. It reads only; it installs, starts and changes nothing.

use std::collections::BTreeMap;
use std::net::{TcpStream, ToSocketAddrs as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const DATABASE_URL: &str = "KRISHIV_PLATFORM_TEST_DATABASE_URL";
const PRIVATE_TERMS: &str = "KRISHIV_PRIVATE_TERMS_FILE";
/// A full build and its test binaries take about this much.
const MIN_FREE_GB: u64 = 20;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// What a check found. `Fail` and `Note` hold the problem and its fix.
#[derive(Debug, PartialEq, Eq)]
enum Finding {
    Ok(String),
    /// Needed only for some work: does not fail the command.
    Note(String, String),
    /// The build, the hooks or the tests stop on it.
    Fail(String, String),
}

/// The machine, as far as the checks look at it. Tests give their own.
trait Machine {
    /// The standard output of a command that succeeded, trimmed.
    fn run(&self, program: &str, args: &[&str]) -> Option<String>;
    fn env(&self, name: &str) -> Option<String>;
    fn can_read(&self, path: &str) -> bool;
    fn connects(&self, host: &str, port: u16) -> bool;
}

/// The versions the repository pins, by tool.
type Pins = BTreeMap<String, String>;

/// Adds the pins of a workflow or script: a `# renovate: ... depName=<tool>` line and the `v=<version>` line after it.
fn renovate_pins(text: &str, pins: &mut Pins) {
    let mut named = None;
    for line in text.lines() {
        if let Some((_, after)) = line.split_once("depName=") {
            named = after.split_whitespace().next();
        } else if let Some((tool, version)) = named.take().zip(line.trim().strip_prefix("v=")) {
            pins.insert(tool.to_owned(), version.trim_matches('"').to_owned());
        }
    }
}

/// Reads the pins from the files that hold them, so that the doctor names no version of its own.
fn read_pins(root: &Path) -> Result<Pins, Vec<String>> {
    let read = |rel: &str| {
        std::fs::read_to_string(root.join(rel)).map_err(|e| vec![format!("doctor: {rel}: {e}")])
    };
    let mut pins = Pins::new();
    renovate_pins(&read(".github/workflows/ci.yml")?, &mut pins);
    renovate_pins(&read(".github/scripts/ci-tool.sh")?, &mut pins);
    let toolchain: toml::Table = toml::from_str(&read("rust-toolchain.toml")?)
        .map_err(|e| vec![format!("doctor: rust-toolchain.toml: {e}")])?;
    if let Some(channel) = toolchain
        .get("toolchain")
        .and_then(|t| t.get("channel"))
        .and_then(toml::Value::as_str)
    {
        pins.insert("rustc".to_owned(), channel.to_owned());
    }
    let ui: serde_json::Value = serde_json::from_str(&read("ui/package.json")?)
        .map_err(|e| vec![format!("doctor: ui/package.json: {e}")])?;
    for tool in ["node", "pnpm"] {
        if let Some(version) = ui
            .pointer(&format!("/engines/{tool}"))
            .and_then(|v| v.as_str())
        {
            pins.insert(tool.to_owned(), version.to_owned());
        }
    }
    for tool in [
        "rustc",
        "cargo-nextest",
        "cargo-deny",
        "sqlx-cli",
        "node",
        "pnpm",
    ] {
        let Some(pin) = pins.get(tool) else {
            return Err(vec![format!(
                "doctor: found no pinned version of {tool}: its pin moved, update `read_pins` (xtask/src/doctor.rs)"
            )]);
        };
        if !is_exact(pin) {
            return Err(vec![format!(
                "doctor: the pin of {tool} is `{pin}`, not one exact version: no installed version can match it"
            )]);
        }
    }
    Ok(pins)
}

/// Whether a pin is one `X.Y.Z` version: a range (`>=26`) or a channel (`stable`) never equals what a tool prints.
fn is_exact(pin: &str) -> bool {
    let core = pin.split(['-', '+']).next().unwrap_or_default();
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The first `X.Y.Z` in a version line (`rustc 1.99.1 (...)`, `v26.15.0`, `sqlx-cli-sqlx 0.9.1`).
fn version_in(line: &str) -> Option<&str> {
    line.split_whitespace()
        .map(|w| w.trim_start_matches('v'))
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.'))
}

/// A tool against its pin: `problem` makes the finding of a missing tool or another version.
fn tool(
    found: Option<&str>,
    pin: &str,
    problem: fn(String, String) -> Finding,
    fix: String,
) -> Finding {
    match found.map(|line| (line, version_in(line))) {
        Some((_, Some(v))) if v == pin => Finding::Ok(pin.to_owned()),
        Some((line, v)) => {
            let first = line.lines().next().unwrap_or_default();
            problem(format!("{} found, {pin} pinned", v.unwrap_or(first)), fix)
        }
        None => problem(format!("not found, {pin} pinned"), fix),
    }
}

/// The host and port of a PostgreSQL URL. The rest, a password among it, is never returned: a URL with an `@` after
/// its authority is refused, because an unescaped `/`, `?` or `#` in the password ends the authority early and
/// what is left of it would read as the host and port.
fn host_port(url: &str) -> Option<(String, u16)> {
    let rest = url
        .strip_prefix("postgres://")
        .or_else(|| url.strip_prefix("postgresql://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if rest[authority.len()..].contains('@') {
        return None;
    }
    let address = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    let (host, port) = if let Some(v6) = address.strip_prefix('[') {
        let (host, after) = v6.split_once(']')?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':')?),
        };
        (host, port)
    } else {
        match address.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (address, None),
        }
    };
    if host.is_empty() {
        return None;
    }
    let port = port.map_or(Some(5432), |p| p.parse().ok())?;
    Some((host.to_owned(), port))
}

fn database(m: &impl Machine) -> Finding {
    let fix = || {
        "start the PostgreSQL container of CONTRIBUTING.md (\"Set up and build\") and export its URL".to_owned()
    };
    let Some(url) = m.env(DATABASE_URL).filter(|u| !u.is_empty()) else {
        return Finding::Fail(
            format!("{DATABASE_URL} is not set: the database tests fail without it"),
            fix(),
        );
    };
    let Some((host, port)) = host_port(&url) else {
        return Finding::Fail(
            format!(
                "{DATABASE_URL} is not a postgres:// URL with a host (percent-encode `/`, `?`, `#` and `@` in its password and parameters)"
            ),
            fix(),
        );
    };
    if m.connects(&host, port) {
        Finding::Ok(format!("{host}:{port} answers"))
    } else {
        Finding::Fail(format!("nothing answers on {host}:{port}"), fix())
    }
}

/// The free space in GB from `df -Pk`: the fourth column of its last line.
fn free_gb(df: &str) -> Option<u64> {
    let kb: u64 = df.lines().last()?.split_whitespace().nth(3)?.parse().ok()?;
    Some(kb / (1024 * 1024))
}

fn disk(m: &impl Machine, root: &str) -> Finding {
    // The target folder may not exist before the first build: ask for the root then.
    let target = m.env("CARGO_TARGET_DIR").filter(|t| !t.is_empty());
    let free = target
        .as_deref()
        .and_then(|t| m.run("df", &["-Pk", t]))
        .or_else(|| m.run("df", &["-Pk", root]));
    match free.as_deref().and_then(free_gb) {
        Some(gb) if gb >= MIN_FREE_GB => Finding::Ok(format!("{gb} GB free")),
        Some(gb) => Finding::Note(
            format!("{gb} GB free: a full build with its tests can take {MIN_FREE_GB} GB"),
            "free some space, or set CARGO_TARGET_DIR to a folder on a larger disk".to_owned(),
        ),
        None => Finding::Note(
            "free space unknown".to_owned(),
            format!("check that `df -Pk {root}` works"),
        ),
    }
}

fn hooks(m: &impl Machine, root: &str) -> Finding {
    let fix = "git config core.hooksPath .githooks".to_owned();
    let path = m.run("git", &["rev-parse", "--git-path", "hooks"]);
    match path.as_deref().map(Path::new) {
        // `join` keeps an absolute path as it is.
        Some(p) if Path::new(root).join(p) == Path::new(root).join(".githooks") => {
            Finding::Ok("the commit and push hooks are on".to_owned())
        }
        Some(p) if p.ends_with(".githooks") => Finding::Note(
            format!(
                "the hooks of another checkout run here, maybe of another version: {}",
                p.display()
            ),
            fix,
        ),
        _ => Finding::Fail("the commit and push hooks are off".to_owned(), fix),
    }
}

/// The list of the push hook, found as `.githooks/pre-push` finds it: the variable, then this clone's setting.
fn private_terms(m: &impl Machine) -> Finding {
    let file = m
        .env(PRIVATE_TERMS)
        .filter(|f| !f.is_empty())
        .or_else(|| {
            m.run(
                "git",
                &["config", "--type=path", "krishiv.privateTermsFile"],
            )
        })
        .filter(|f| !f.is_empty() && f != "/dev/null");
    match file {
        Some(f) if m.can_read(&f) => Finding::Ok("the list is there".to_owned()),
        Some(_) => Finding::Fail(
            "the list that is set cannot be read: the push hook stops".to_owned(),
            format!("correct {PRIVATE_TERMS} or `git config krishiv.privateTermsFile <path>`"),
        ),
        None => Finding::Note(
            "no list set (maintainers only)".to_owned(),
            "git config krishiv.privateTermsFile <path>".to_owned(),
        ),
    }
}

/// Every check, in the order it is printed.
fn checks(m: &impl Machine, pins: &Pins, root: &str) -> Vec<(&'static str, Finding)> {
    let pin = |t: &str| pins.get(t).map_or("", String::as_str);
    // The `cargo-*` binaries themselves, not `cargo <tool>`: a wrapper around cargo may wait for a build slot.
    let crate_tool = |name: &str, args: &[&str], problem: fn(String, String) -> Finding| {
        tool(
            m.run(
                if name == "sqlx-cli" {
                    "cargo-sqlx"
                } else {
                    name
                },
                args,
            )
            .as_deref(),
            pin(name),
            problem,
            format!("cargo install {name} --version {} --locked", pin(name)),
        )
    };
    let present = |found: Option<String>, name: &str, why: &str, fix: &str| {
        if found.is_some() {
            Finding::Ok("found".to_owned())
        } else {
            Finding::Note(format!("{name}: {why}"), fix.to_owned())
        }
    };
    vec![
        (
            "rustc",
            tool(
                m.run("rustc", &["--version"]).as_deref(),
                pin("rustc"),
                Finding::Fail,
                "run `rustup toolchain install` in the repository, and unset RUSTUP_TOOLCHAIN"
                    .to_owned(),
            ),
        ),
        ("hooks", hooks(m, root)),
        (
            "cargo-nextest",
            crate_tool("cargo-nextest", &["nextest", "--version"], Finding::Fail),
        ),
        (
            "cargo-deny",
            crate_tool("cargo-deny", &["--version"], Finding::Fail),
        ),
        (
            "sqlx-cli",
            crate_tool("sqlx-cli", &["sqlx", "--version"], Finding::Note),
        ),
        ("database", database(m)),
        ("disk", disk(m, root)),
        (
            "docker",
            present(
                m.run("docker", &["version", "--format", "{{.Server.Version}}"]),
                "docker",
                "no answer: the compute tests and the test database container need it",
                "install Docker and start it, or add yourself to its group",
            ),
        ),
        (
            "gitleaks",
            present(
                m.run("gitleaks", &["version"]),
                "gitleaks",
                "not found: the push hook leaves out the secrets scan",
                "install it from https://github.com/gitleaks/gitleaks/releases",
            ),
        ),
        ("private terms", private_terms(m)),
        (
            "node",
            tool(
                m.run("node", &["--version"]).as_deref(),
                pin("node"),
                Finding::Note,
                format!(
                    "install Node.js {} (only for ui/ and sdks/typescript/)",
                    pin("node")
                ),
            ),
        ),
        (
            "pnpm",
            tool(
                m.run("pnpm", &["--version"]).as_deref(),
                pin("pnpm"),
                Finding::Note,
                "corepack enable (only for ui/ and sdks/typescript/)".to_owned(),
            ),
        ),
    ]
}

/// The lines to print, and the names of the checks that failed.
fn render(found: &[(&'static str, Finding)]) -> (String, Vec<&'static str>) {
    let mut out = String::new();
    let mut failed = Vec::new();
    for (name, finding) in found {
        match finding {
            Finding::Ok(what) => out.push_str(&format!("ok    {name}: {what}\n")),
            Finding::Note(what, fix) => {
                out.push_str(&format!("note  {name}: {what}\n      fix: {fix}\n"));
            }
            Finding::Fail(what, fix) => {
                failed.push(*name);
                out.push_str(&format!("FAIL  {name}: {what}\n      fix: {fix}\n"));
            }
        }
    }
    (out, failed)
}

/// This machine.
struct Real {
    root: PathBuf,
}

impl Machine for Real {
    fn run(&self, program: &str, args: &[&str]) -> Option<String> {
        let out = Command::new(program)
            .args(args)
            .current_dir(&self.root)
            // Cargo sets the toolchain for what it runs; without it rustup reads rust-toolchain.toml, as a shell does.
            .env_remove("RUSTUP_TOOLCHAIN")
            // `rustc --version` must not install the toolchain: the doctor only looks.
            .env("RUSTUP_AUTO_INSTALL", "0")
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        out.status.success().then_some(text)
    }

    fn env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn can_read(&self, path: &str) -> bool {
        std::fs::File::open(self.root.join(path))
            .is_ok_and(|f| f.metadata().is_ok_and(|m| m.is_file()))
    }

    fn connects(&self, host: &str, port: u16) -> bool {
        (host, port).to_socket_addrs().is_ok_and(|mut addresses| {
            addresses.any(|a| TcpStream::connect_timeout(&a, CONNECT_TIMEOUT).is_ok())
        })
    }
}

/// `cargo xtask doctor`: prints every check, and fails when one that the build, the hooks or the tests need fails.
pub(crate) fn command(root: &Path, args: &[String]) -> Result<(), Vec<String>> {
    if !args.is_empty() {
        return Err(vec!["usage: cargo xtask doctor".to_owned()]);
    }
    let pins = read_pins(root)?;
    let machine = Real {
        root: root.to_owned(),
    };
    let (text, failed) = render(&checks(&machine, &pins, &root.to_string_lossy()));
    print!("{text}");
    if failed.is_empty() {
        Ok(())
    } else {
        Err(vec![format!("doctor: to fix: {}", failed.join(", "))])
    }
}

#[cfg(test)]
#[path = "doctor_tests.rs"]
mod tests;
