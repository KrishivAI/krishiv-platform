// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `krishiv-collector`: see [`krishiv_platform_collector::sidecar`]. Exit status 2 for an error.

use std::process::ExitCode;

use krishiv_platform_collector::sidecar::{self, Settings, SidecarError};

fn say(line: &str) {
    eprintln!("krishiv-collector: {line}");
}

fn start() -> Result<(), SidecarError> {
    let settings = Settings::read(|name| std::env::var(name).ok())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|source| SidecarError::Io {
            what: "runtime",
            source,
        })?;
    sidecar::run(&settings, &runtime, &say)
}

fn main() -> ExitCode {
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            say(&e.to_string());
            ExitCode::from(2)
        }
    }
}
