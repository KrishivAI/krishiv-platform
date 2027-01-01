// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `cargo xtask install-bundle --release FILE --out DIR`: renders one release's `install.sh` and `compose.yml`
//! from the templates in `deploy/` (I2, I7; AO1-1).
//!
//! The release file names the version, each image by digest, the compose file's address and each binary
//! archive's address and SHA-256. Rendering refuses an image without `@sha256:<64 hex>` or with a tag, an
//! address that is not `https://`, a malformed SHA-256 or version, and any placeholder left over, so a
//! rendered bundle never fetches anything unpinned. `install.sh` carries the rendered compose file's SHA-256
//! and the host CLI inline.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;

/// The template files, relative to the repository root.
pub(crate) const COMPOSE_TEMPLATE: &str = "deploy/compose/compose.yml";
/// The installer template.
pub(crate) const INSTALL_TEMPLATE: &str = "deploy/install/install.sh";
/// The compose form's host CLI, carried inside `install.sh`.
pub(crate) const HOST_CLI: &str = "deploy/install/krishiv";
/// The SQL that makes the database roles, carried inside `install.sh` (`krishiv-platform-store`'s `BOOTSTRAP_SQL`).
pub(crate) const ROLES_SQL: &str = "crates/krishiv-platform-store/src/bootstrap_roles.sql";
/// The here-document delimiter that carries [`ROLES_SQL`] inside `install.sh`.
const ROLES_SQL_EOF: &str = "KRISHIV_ROLES_SQL_EOF";
/// The here-document delimiter that carries the host CLI inside `install.sh`.
const HOST_CLI_EOF: &str = "KRISHIV_HOST_CLI_EOF";
/// The release workflow whose keyless signature `install.sh` checks when `cosign` is installed.
const SIGNER: &str =
    "https://github.com/KrishivAI/krishiv-platform/.github/workflows/release.yml@refs/tags/v";

const USAGE: &str = "usage: cargo xtask install-bundle --release FILE --out DIR";

/// One release, as the release file states it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Release {
    /// `MAJOR.MINOR.PATCH`, optionally `-<pre-release>`.
    pub(crate) version: String,
    /// Where the rendered compose file is published.
    pub(crate) compose_url: String,
    /// The four images of the compose form (the computes' engine is inside platformd's).
    pub(crate) images: Images,
    /// The single-binary form's archives.
    pub(crate) binary: Binaries,
}

/// The compose form's images, each `name@sha256:<digest>`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Images {
    pub(crate) platformd: String,
    pub(crate) postgres: String,
    pub(crate) minio: String,
    pub(crate) dataplane: String,
}

/// The binary archive per architecture.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binaries {
    pub(crate) x86_64: Binary,
    pub(crate) aarch64: Binary,
}

/// One binary archive: where it is and its SHA-256.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binary {
    pub(crate) url: String,
    pub(crate) sha256: String,
}

/// The four template texts.
pub(crate) struct Templates<'a> {
    pub(crate) compose: &'a str,
    pub(crate) install: &'a str,
    pub(crate) host_cli: &'a str,
    pub(crate) roles_sql: &'a str,
}

/// A rendered bundle.
#[derive(Debug)]
pub(crate) struct Bundle {
    pub(crate) compose: String,
    pub(crate) install: String,
}

/// `cargo xtask install-bundle`.
pub(crate) fn command(root: &Path, args: &[String]) -> Result<(), Vec<String>> {
    let (release_path, out) = match args {
        [a, r, b, o] if a == "--release" && b == "--out" => (r, o),
        [b, o, a, r] if a == "--release" && b == "--out" => (r, o),
        _ => return Err(vec![USAGE.to_owned()]),
    };
    let read =
        |p: &Path| std::fs::read_to_string(p).map_err(|e| vec![format!("{}: {e}", p.display())]);
    let release: Release = toml::from_str(&read(Path::new(release_path))?)
        .map_err(|e| vec![format!("{release_path}: {e}")])?;
    let compose = read(&root.join(COMPOSE_TEMPLATE))?;
    let install = read(&root.join(INSTALL_TEMPLATE))?;
    let host_cli = read(&root.join(HOST_CLI))?;
    let roles_sql = read(&root.join(ROLES_SQL))?;
    let templates = Templates {
        compose: &compose,
        install: &install,
        host_cli: &host_cli,
        roles_sql: &roles_sql,
    };
    let bundle = render(&release, &templates, &sha256_hex)?;
    let out = Path::new(out);
    std::fs::create_dir_all(out).map_err(|e| vec![format!("{}: {e}", out.display())])?;
    let write = |name: &str, text: &str| {
        let p = out.join(name);
        std::fs::write(&p, text).map_err(|e| vec![format!("{}: {e}", p.display())])
    };
    write("compose.yml", &bundle.compose)?;
    write("install.sh", &bundle.install)?;
    make_executable(&out.join("install.sh"))?;
    println!(
        "install-bundle: {} wrote {}/compose.yml and {}/install.sh",
        release.version,
        out.display(),
        out.display()
    );
    Ok(())
}

#[cfg(unix)]
fn make_executable(p: &Path) -> Result<(), Vec<String>> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| vec![format!("{}: {e}", p.display())])
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> Result<(), Vec<String>> {
    Ok(())
}

/// Renders both files, or every reason it refuses.
pub(crate) fn render(
    release: &Release,
    t: &Templates<'_>,
    sha256: &dyn Fn(&[u8]) -> Result<String, String>,
) -> Result<Bundle, Vec<String>> {
    let mut errors = check(release);
    for (path, text, eof) in [
        (HOST_CLI, t.host_cli, HOST_CLI_EOF),
        (ROLES_SQL, t.roles_sql, ROLES_SQL_EOF),
    ] {
        if text.lines().any(|l| l == eof) {
            errors.push(format!(
                "{path}: a line `{eof}` would end install.sh's here-document"
            ));
        }
    }
    let images = [
        ("IMAGE_PLATFORMD", release.images.platformd.as_str()),
        ("IMAGE_POSTGRES", release.images.postgres.as_str()),
        ("IMAGE_MINIO", release.images.minio.as_str()),
        ("IMAGE_DATAPLANE", release.images.dataplane.as_str()),
    ];
    for (key, _) in images {
        if !t.compose.contains(&placeholder(key)) {
            errors.push(format!(
                "{COMPOSE_TEMPLATE}: no {} to fill",
                placeholder(key)
            ));
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let compose = fill(t.compose, &images);
    let compose_sha = sha256(compose.as_bytes()).map_err(|e| vec![e])?;
    let signer = format!("{SIGNER}{}", release.version);
    let mut manifest = vec![
        ("VERSION", release.version.as_str()),
        ("COMPOSE_URL", release.compose_url.as_str()),
        ("COMPOSE_SHA256", compose_sha.as_str()),
        ("BINARY_URL_X86_64", release.binary.x86_64.url.as_str()),
        (
            "BINARY_SHA256_X86_64",
            release.binary.x86_64.sha256.as_str(),
        ),
        ("BINARY_URL_AARCH64", release.binary.aarch64.url.as_str()),
        (
            "BINARY_SHA256_AARCH64",
            release.binary.aarch64.sha256.as_str(),
        ),
        ("SIGNER_IDENTITY", signer.as_str()),
    ];
    manifest.extend(images);
    for (key, _) in &manifest {
        if !t.install.contains(&placeholder(key)) {
            errors.push(format!(
                "{INSTALL_TEMPLATE}: no {} to fill",
                placeholder(key)
            ));
        }
    }
    for key in ["HOST_CLI", "ROLES_SQL"] {
        if !t.install.lines().any(|l| l == placeholder(key)) {
            errors.push(format!(
                "{INSTALL_TEMPLATE}: no {} line to fill",
                placeholder(key)
            ));
        }
    }
    // The two files go in last, so a placeholder inside one is never filled and is refused below.
    let body = |text: &'_ str| text.strip_suffix('\n').unwrap_or(text).to_owned();
    let install = fill(t.install, &manifest)
        .replacen(&placeholder("ROLES_SQL"), &body(t.roles_sql), 1)
        .replacen(&placeholder("HOST_CLI"), &body(t.host_cli), 1);
    for (name, text) in [("compose.yml", &compose), ("install.sh", &install)] {
        let left = leftovers(text);
        if !left.is_empty() {
            errors.push(format!(
                "{name}: placeholders left over: {}",
                left.join(", ")
            ));
        }
    }
    if errors.is_empty() {
        Ok(Bundle { compose, install })
    } else {
        Err(errors)
    }
}

fn placeholder(key: &str) -> String {
    format!("@@{key}@@")
}

fn fill(text: &str, values: &[(&str, &str)]) -> String {
    values.iter().fold(text.to_owned(), |acc, (k, v)| {
        acc.replace(&placeholder(k), v)
    })
}

/// Every `@@...` left in a text, as written (one line's worth at most).
fn leftovers(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in text.lines() {
        let mut rest = line;
        while let Some(i) = rest.find("@@") {
            let tail = &rest[i + 2..];
            let end = tail.find("@@").map_or(tail.len(), |j| j + 2);
            let token = format!("@@{}", &tail[..end.min(tail.len())]);
            if !found.contains(&token) {
                found.push(token);
            }
            rest = &tail[end.min(tail.len())..];
        }
    }
    found
}

/// Every reason the release file is refused.
pub(crate) fn check(r: &Release) -> Vec<String> {
    let mut errors = Vec::new();
    if !is_version(&r.version) {
        errors.push(format!(
            "version `{}`: expected MAJOR.MINOR.PATCH[-pre]",
            r.version
        ));
    }
    for (name, image) in [
        ("platformd", &r.images.platformd),
        ("postgres", &r.images.postgres),
        ("minio", &r.images.minio),
        ("dataplane", &r.images.dataplane),
    ] {
        if let Err(e) = check_image(image) {
            errors.push(format!("images.{name} `{image}`: {e}"));
        }
    }
    for (name, url) in [
        ("compose_url", &r.compose_url),
        ("binary.x86_64.url", &r.binary.x86_64.url),
        ("binary.aarch64.url", &r.binary.aarch64.url),
    ] {
        if !is_https(url) {
            errors.push(format!(
                "{name} `{url}`: expected an https:// address with no quote, space or `$`"
            ));
        }
    }
    for (name, sum) in [
        ("binary.x86_64.sha256", &r.binary.x86_64.sha256),
        ("binary.aarch64.sha256", &r.binary.aarch64.sha256),
    ] {
        if !is_sha256(sum) {
            errors.push(format!("{name} `{sum}`: expected 64 lowercase hex digits"));
        }
    }
    errors
}

/// `name@sha256:<64 hex>`, the name without a tag.
pub(crate) fn check_image(image: &str) -> Result<(), &'static str> {
    let Some((name, digest)) = image.split_once('@') else {
        return Err("no digest: name it as name@sha256:<64 hex>, never by tag");
    };
    let Some(hex) = digest.strip_prefix("sha256:") else {
        return Err("the digest is not sha256:<64 hex>");
    };
    if !is_sha256(hex) {
        return Err("the digest is not sha256:<64 hex>");
    }
    let ok_char = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-/:".contains(c);
    if name.is_empty() || !name.chars().all(ok_char) {
        return Err("the image name is empty or has characters outside a-z 0-9 . _ - / :");
    }
    // A registry may carry a port (`host:5000/name`); a colon in the last part is a tag.
    if name
        .rsplit('/')
        .next()
        .is_some_and(|last| last.contains(':'))
    {
        return Err("a tag beside the digest: name it by digest only");
    }
    Ok(())
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_https(url: &str) -> bool {
    url.strip_prefix("https://").is_some_and(|rest| {
        !rest.is_empty()
            && !url
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || "'\"\\`$".contains(c))
    })
}

fn is_version(v: &str) -> bool {
    let (core, pre) = v.split_once('-').map_or((v, None), |(c, p)| (c, Some(p)));
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && pre.is_none_or(|p| {
            !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
        })
}

/// SHA-256 of `bytes` as lowercase hex, by `sha256sum` (or `shasum -a 256` where that is missing).
pub(crate) fn sha256_hex(bytes: &[u8]) -> Result<String, String> {
    let tools: [(&str, &[&str]); 2] = [("sha256sum", &[]), ("shasum", &["-a", "256"])];
    for (tool, args) in tools {
        let Ok(mut child) = Command::new(tool)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(bytes).map_err(|e| format!("{tool}: {e}"))?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("{tool}: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let hex = text.split_whitespace().next().unwrap_or_default();
        if out.status.success() && is_sha256(hex) {
            return Ok(hex.to_owned());
        }
        return Err(format!("{tool} failed"));
    }
    Err("neither sha256sum nor shasum is installed".to_owned())
}

#[cfg(test)]
#[path = "install_bundle_tests.rs"]
mod tests;
