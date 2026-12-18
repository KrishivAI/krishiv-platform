// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What `platformd init` reads from its environment, until `platformd`'s configuration lands:
//! `KRISHIV_DATABASE_XORG_URL_FILE`, a file holding the cross-organization role's connection URL (the name the install,
//! AO1-1, gives the database credential), and `KRISHIV_CONSOLE_URL`, the console's origin (default
//! [`DEFAULT_CONSOLE_URL`]). The URL is read from a file so that it never appears in a process listing.

use std::str::FromStr as _;
use std::time::Duration;

use krishiv_platform_store::{Store, StoreConfig};
use sqlx::postgres::PgConnectOptions;

use crate::init::{DEFAULT_CONSOLE_URL, InitError};

/// The variable naming the file with the cross-organization role's database URL.
pub const DATABASE_URL_FILE: &str = "KRISHIV_DATABASE_XORG_URL_FILE";
/// The variable holding the console's origin.
pub const CONSOLE_URL: &str = "KRISHIV_CONSOLE_URL";

/// Checks the console's origin: `http://` or `https://`, a host, and no path, query or fragment, written as a
/// browser sends it in `Origin` (the API compares the two byte for byte): a lower-case host and no default port
/// (`:443` for `https`, `:80` for `http`). A value a browser never sends would refuse every console change, so it is
/// refused here, at start.
///
/// # Errors
/// [`InitError::Failed`] naming the value.
pub fn check_console(value: &str) -> Result<String, InitError> {
    let trimmed = value.trim_end_matches('/');
    let (rest, default_port) = match trimmed.strip_prefix("https://") {
        Some(rest) => (Some(rest), ":443"),
        None => (trimmed.strip_prefix("http://"), ":80"),
    };
    match rest {
        Some(host)
            if !host.is_empty()
                && !host.contains(['/', '?', '#', '@'])
                && !host.chars().any(char::is_whitespace) =>
        {
            if host.chars().any(|c| c.is_ascii_uppercase()) || host.ends_with(default_port) {
                return Err(InitError::Failed(format!(
                    "{CONSOLE_URL} `{value}` is not written as a browser sends its origin: use a lower-case host \
                     and leave out the scheme's default port"
                )));
            }
            Ok(trimmed.to_owned())
        }
        _ => Err(InitError::Failed(format!(
            "{CONSOLE_URL} `{value}` is not an origin (http:// or https://, a host and an optional port, no path)"
        ))),
    }
}

/// The console's origin from `env`: [`CONSOLE_URL`], checked, or [`DEFAULT_CONSOLE_URL`] when it is unset or empty.
/// `serve`, `init` and `status` all read it here, so they cannot name different addresses.
///
/// # Errors
/// [`InitError::Failed`] when the value is not an origin ([`check_console`]).
pub fn console_url(env: impl Fn(&str) -> Option<String>) -> Result<String, InitError> {
    match env(CONSOLE_URL).filter(|url| !url.is_empty()) {
        Some(url) => check_console(&url),
        None => Ok(DEFAULT_CONSOLE_URL.to_owned()),
    }
}

/// Builds the store `init` uses and the console's origin from `env` (a variable's value by name).
///
/// Only the cross-organization pool is used; the store connects lazily, so the other three pools, given the same
/// options, never open a connection. The pool checks at connect that it is logged in as `krishiv_platform_xorg`,
/// so a URL naming another role fails there.
///
/// # Errors
/// [`InitError::Failed`] when the variable is missing, the file cannot be read or holds no URL, or the console's
/// origin is not one.
pub fn init_store(env: &dyn Fn(&str) -> Option<String>) -> Result<(Store, String), InitError> {
    let console = console_url(env)?;
    let path = env(DATABASE_URL_FILE)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| {
            InitError::Failed(format!(
                "{DATABASE_URL_FILE} is not set: it names the file with the cross-organization role's database URL"
            ))
        })?;
    let url = std::fs::read_to_string(&path)
        .map_err(|e| InitError::Failed(format!("{DATABASE_URL_FILE} `{path}`: {e}")))?;
    // The error is not shown: it may quote the URL, and with it the password.
    let options = PgConnectOptions::from_str(url.trim()).map_err(|_| {
        InitError::Failed(format!(
            "{DATABASE_URL_FILE} `{path}` does not hold a postgres:// URL"
        ))
    })?;
    let store = Store::connect_lazy(&StoreConfig {
        app: options.clone(),
        cross_org: options.clone(),
        position: options.clone(),
        // Lazy: `init` never opens it (no partition call).
        housekeeping: options,
        app_max_connections: 1,
        cross_org_max_connections: 1,
        acquire_timeout: Duration::from_secs(30),
    });
    Ok((store, console))
}

#[cfg(test)]
mod tests {
    use super::{CONSOLE_URL, DATABASE_URL_FILE, check_console, init_store};
    use crate::init::{DEFAULT_CONSOLE_URL, link_url};

    /// The setup link's origin is `KRISHIV_CONSOLE_URL` (the owner's test instance printed a localhost link while
    /// the variable was not passed): `init_store` hands the checked value on, and the default only when unset.
    #[tokio::test]
    async fn the_link_origin_is_krishiv_console_url() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::DirBuilderExt as _;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        // A test-only scratch directory, created exclusively (0700, failing on an existing name); it holds a
        // dummy URL that is never connected to.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!(
            "platformd-console-url-{}-{nanos}",
            std::process::id()
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let file = dir.join("xorg.url");
        // Never connected: the pools connect lazily.
        std::fs::write(
            &file,
            "postgres://krishiv_platform_xorg:x@127.0.0.1:1/krishiv_platform\n",
        )?;
        let path = file.to_string_lossy().into_owned();
        let console_for = |console: Option<&str>| {
            let env = |name: &str| match name {
                DATABASE_URL_FILE => Some(path.clone()),
                CONSOLE_URL => console.map(str::to_owned),
                _ => None,
            };
            init_store(&env).map(|(_, origin)| origin)
        };
        let origin = console_for(Some("https://krishiv-test.example.ts.net/"))?;
        assert_eq!(origin, "https://krishiv-test.example.ts.net");
        assert_eq!(
            link_url(&origin, "s3cr3t"),
            "https://krishiv-test.example.ts.net/setup/s3cr3t"
        );
        assert_eq!(console_for(None)?, DEFAULT_CONSOLE_URL);
        // Empty is unset, as `serve` reads it.
        assert_eq!(console_for(Some(""))?, DEFAULT_CONSOLE_URL);
        assert!(console_for(Some("krishiv-test.example.ts.net")).is_err());
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn console_origins() {
        for (given, kept) in [
            ("http://localhost:8470", "http://localhost:8470"),
            (
                "https://console.example.com/",
                "https://console.example.com",
            ),
            ("http://[::1]:8470", "http://[::1]:8470"),
            // Another scheme's default port is a port like any other.
            (
                "http://console.example.com:443",
                "http://console.example.com:443",
            ),
            (
                "https://console.example.com:80",
                "https://console.example.com:80",
            ),
            (
                "https://console.example.com:4430",
                "https://console.example.com:4430",
            ),
        ] {
            assert_eq!(check_console(given).ok().as_deref(), Some(kept), "{given}");
        }
        for bad in [
            "",
            "localhost:8470",
            "ftp://h",
            "http://",
            "http://h/console",
            "http://h?x",
            "http://u@h",
            "http://h #",
            // Not as a browser sends it: `Origin` has a lower-case host and no default port.
            "https://Console.example.com",
            "https://console.example.com:443",
            "http://console.example.com:80/",
            "http://[::1]:80",
        ] {
            assert!(check_console(bad).is_err(), "{bad} passed");
        }
    }
}
