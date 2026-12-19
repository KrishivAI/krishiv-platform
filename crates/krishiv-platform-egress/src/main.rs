// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `krishiv-egress-proxy --state <directory>`: the egress proxy of one machine's sandboxes. It serves what the
//! directory's `wanted.json` names until SIGTERM or SIGINT; exit status 2 for an error at start.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use krishiv_platform_egress::proxy::Proxy;
use krishiv_platform_egress::state_dir::StateDir;
use krishiv_platform_outbound::{SystemResolver, TcpDial};
use krishiv_platform_telemetry::LevelFilter;
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "usage: krishiv-egress-proxy --state <directory>";

fn state_path() -> Option<PathBuf> {
    // The command line names one directory; no security decision reads it (argv[0] is skipped).
    // nosemgrep: rust.lang.security.args-os.args-os
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(path), None) if flag == "--state" => Some(PathBuf::from(path)),
        _ => None,
    }
}

async fn serve(state: StateDir) -> std::io::Result<()> {
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut proxy = Proxy::new(Arc::new(SystemResolver), Arc::new(TcpDial));
    tokio::select! {
        () = state.follow(&mut proxy) => {}
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    Ok(())
}

fn start() -> Result<(), String> {
    let state = StateDir::new(state_path().ok_or(USAGE)?);
    krishiv_platform_telemetry::init(LevelFilter::INFO).map_err(|e| format!("log: {e}"))?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime: {e}"))?
        .block_on(serve(state))
        .map_err(|e| format!("signals: {e}"))
}

fn main() -> ExitCode {
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("krishiv-egress-proxy: {e}");
            ExitCode::from(2)
        }
    }
}
