// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `krishiv-router --config <file>`: the router program (router.md section 8). It reads its config, binds,
//! and runs until a listener fails; exit status 2 for a config or bind error, 1 for a listener that failed.

use std::path::PathBuf;
use std::process::ExitCode;

use krishiv_router::config::RouterConfig;
use krishiv_router::server::Router;

const USAGE: &str = "usage: krishiv-router --config <file>";

fn config_path() -> Option<PathBuf> {
    // The command line names one config file; no security decision reads it (argv[0] is skipped).
    // nosemgrep: rust.lang.security.args-os.args-os
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(path), None) if flag == "--config" => Some(PathBuf::from(path)),
        _ => None,
    }
}

fn main() -> ExitCode {
    let Some(path) = config_path() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let config = match RouterConfig::load(&path) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("krishiv-router: {e}");
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("krishiv-router: runtime: {e}");
            return ExitCode::from(2);
        }
    };
    runtime.block_on(async {
        let router = match Router::bind(&config).await {
            Ok(router) => router,
            Err(e) => {
                eprintln!("krishiv-router: bind: {e}");
                return ExitCode::from(2);
            }
        };
        if let Some(e) = router.file_error() {
            eprintln!("krishiv-router: snapshot file not used, waiting for platformd: {e}");
        }
        match router.run().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("krishiv-router: {e}");
                ExitCode::from(1)
            }
        }
    })
}
