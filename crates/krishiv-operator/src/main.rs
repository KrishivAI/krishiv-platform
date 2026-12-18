// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `krishiv-operator --config <file>`: the operator of one install, run in the cluster with its service account.
//! It runs until `SIGTERM`; exit status 2 for a command line, config or client error.

use std::path::PathBuf;
use std::process::ExitCode;

use krishiv_operator::config::OperatorConfig;
use krishiv_operator::kube_cluster::{self, KubeCluster};
use krishiv_operator::run::run;
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "usage: krishiv-operator --config <file>";

fn config_path() -> Option<PathBuf> {
    // The command line names one config file; no security decision reads it (argv[0] is skipped).
    // nosemgrep: rust.lang.security.args-os.args-os
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(path), None) if flag == "--config" => Some(PathBuf::from(path)),
        _ => None,
    }
}

fn fail(what: &str, e: &dyn std::fmt::Display) -> ExitCode {
    eprintln!("krishiv-operator: {what}: {e}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let Some(path) = config_path() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let config = match OperatorConfig::load(&path) {
        Ok(config) => config,
        Err(e) => return fail("config", &e),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return fail("runtime", &e),
    };
    runtime.block_on(async {
        let inferred = match kube::Config::infer().await {
            Ok(inferred) => inferred,
            Err(e) => return fail("client config", &e),
        };
        let client = match kube_cluster::client(inferred) {
            Ok(client) => client,
            Err(e) => return fail("client", &e),
        };
        let mut term = match signal(SignalKind::terminate()) {
            Ok(term) => term,
            Err(e) => return fail("signal", &e),
        };
        let cluster = KubeCluster::new(client, config.namespace());
        run(cluster, &config, async move {
            term.recv().await;
        })
        .await;
        ExitCode::SUCCESS
    })
}
