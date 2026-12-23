// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The console's files on the public listener.

use axum::Router;
use krishiv_platform_api::console::Console;

use super::config::ServeConfig;
use super::{ServeError, log};

/// The console's built files compiled in by the `console` feature (`build.rs`); empty without the feature or
/// without a build, and then the public listener answers console paths with a one-line page.
pub static CONSOLE_FILES: &[(&str, &[u8])] =
    include!(concat!(env!("OUT_DIR"), "/console_files.rs"));

/// The object store's address for the console's `connect-src`, or `None` with a log line when the policy header cannot
/// name its host: the store works for the server, so `serve` starts, and only uploads from the browser do not.
pub(super) fn browser_origin(endpoint: &str) -> Option<&str> {
    let known = Console::can_connect_to(endpoint);
    if !known {
        log(
            "console",
            &format!(
                "{}: the browser cannot upload to `{endpoint}`: the policy header cannot name it",
                crate::object_store::URL
            ),
        );
    }
    known.then_some(endpoint)
}

/// Serves the console's files beside `public_router`.
pub(super) fn console_routes(
    config: &ServeConfig,
    public_router: Router,
) -> Result<Router, ServeError> {
    let console = match &config.console_dir {
        Some(dir) => Console::dir(dir)?,
        None => Console::compiled(CONSOLE_FILES)?,
    };
    // The page sends a file's parts to the store itself, at the address their URLs are signed for.
    let store_origin = config
        .object_store
        .as_ref()
        .and_then(|store| store.public_address(&config.console_url))
        .and_then(browser_origin);
    let console = console.connect_to(store_origin.as_slice())?;
    log("console", &format!("{console:?}"));
    Ok(console.serve(public_router))
}
