// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `krishiv-dataplane --config <file>`: the data plane program. It reads its config, binds, and serves until SIGTERM
//! or SIGINT; exit status 2 for an error at start.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use krishiv_dataplane::config::Config;
use krishiv_dataplane::external::{External, harden};
use krishiv_dataplane::files::NotConnected;
use krishiv_dataplane::server::Dataplane;
use krishiv_platform_telemetry::LevelFilter;
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "usage: krishiv-dataplane --config <file>";

fn config_path() -> Option<PathBuf> {
    // The command line names one config file; no security decision reads it (argv[0] is skipped).
    // nosemgrep: rust.lang.security.args-os.args-os
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(path), None) if flag == "--config" => Some(PathBuf::from(path)),
        _ => None,
    }
}

/// SIGTERM (the orchestrator's stop) or SIGINT, both installed now.
fn signals() -> std::io::Result<impl Future<Output = ()> + Send> {
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    })
}

async fn serve(config: Config) -> Result<(), String> {
    let stop = signals().map_err(|e| format!("signals: {e}"))?;
    match config {
        Config::Dataplane(config) => {
            let program = Dataplane::bind(config, Arc::new(NotConnected))
                .await
                .map_err(|e| e.to_string())?;
            program.run(stop).await;
        }
        Config::External(config) => {
            let role = External::bind(config).await.map_err(|e| e.to_string())?;
            role.run(stop).await;
        }
    }
    Ok(())
}

fn start() -> Result<(), String> {
    let path = config_path().ok_or(USAGE)?;
    let config = Config::load(&path).map_err(|e| e.to_string())?;
    if matches!(config, Config::External(_)) {
        // Before the first thread and the first password.
        harden().map_err(|e| e.to_string())?;
    }
    krishiv_platform_telemetry::init(LevelFilter::INFO).map_err(|e| format!("log: {e}"))?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime: {e}"))?
        .block_on(serve(config))
}

fn main() -> ExitCode {
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("krishiv-dataplane: {e}");
            ExitCode::from(2)
        }
    }
}
