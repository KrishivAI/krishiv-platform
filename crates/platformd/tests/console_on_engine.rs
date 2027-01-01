// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The built console in a real browser, on a real `platformd` with a real engine: the setup link, the first person
//! and their passkey, a second sign-in, and a query on the `default` compute that the setup made. The console's own
//! browser tests answer its calls with stubs; this one has none (`ui/apps/console/tests-engine`).
#![cfg(target_os = "linux")]

use std::error::Error;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::backend::EngineArtifact;
use krishiv_platform_computes::local::LocalConfig;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::compute_loop::{Computes, LocalComputes};
use platformd::compute_specs::MemberEngine;
use platformd::init::{self, parse_args};
use platformd::serve::{ServeConfig, start};
use platformd::settings_file::{JobSettings, MailSettings};
use tokio::process::Command;
use tokio::sync::oneshot;

type TestResult = Result<(), Box<dyn Error>>;

/// Ends the members under `root`: they outlive `platformd` (the local backend's rule).
fn end_members(root: &Path) {
    let Ok(members) = std::fs::read_dir(root) else {
        return;
    };
    for member in members.flatten() {
        let pid = std::fs::read(member.path().join("state.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|state| state.get("pid")?.as_i64());
        if let Some(pid) = pid {
            let _ = std::process::Command::new("kill")
                .arg(pid.to_string())
                .status();
        }
    }
}

/// The engine release that this platform is tested against.
fn pinned_engine_version() -> Result<String, Box<dyn Error>> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine-version.toml");
    let pinned: toml::Table = toml::from_str(&std::fs::read_to_string(file)?)?;
    let version = pinned.get("version").and_then(toml::Value::as_str);
    Ok(version
        .ok_or("engine-version.toml has no version")?
        .to_owned())
}

/// Run it with a built console (`pnpm build` in `ui/apps/console`), Docker, and
/// `KRISHIV_PLATFORM_TEST_ENGINE=<krishiv binary> cargo nextest run -p platformd --run-ignored only -E
/// 'test(=a_new_install_answers_a_query_in_the_browser)'`. The merge queue runs it with the pinned engine.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the built console, Docker and an engine binary in KRISHIV_PLATFORM_TEST_ENGINE"]
async fn a_new_install_answers_a_query_in_the_browser() -> TestResult {
    let engine = std::env::var_os("KRISHIV_PLATFORM_TEST_ENGINE")
        .ok_or("KRISHIV_PLATFORM_TEST_ENGINE names no engine binary")?;
    let console = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../ui/apps/console")
        .canonicalize()?;
    let db = TestDb::new().await?;
    let base = tempfile::tempdir()?;
    let members = base.path().join("computes");
    // The console's address is part of what a passkey signs, so the port is chosen before the start.
    let public: SocketAddr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let console_url = format!("http://localhost:{}", public.port());
    let config = ServeConfig {
        app: db.options(Role::App),
        cross_org: db.options(Role::CrossOrg),
        position: db.options(Role::Position),
        housekeeping: db.options(Role::Housekeeping),
        public,
        ops: "127.0.0.1:0".parse()?,
        object_store: None,
        console_dir: Some(console.join("build")),
        forwarded: None,
        console_url: console_url.clone(),
        programs_socket: None,
        programs_tls: None,
        compute_internal: None,
        router: None,
        authority_dir: Some(base.path().join("authority")),
        computes: Some(Computes::Local(LocalComputes {
            engine: MemberEngine {
                artifact: EngineArtifact::Binary(engine.into()),
                version: pinned_engine_version()?,
                member_id: false,
                catalogs: false,
                statements: false,
                pipelines: false,
                foreign: None,
                metric_views: false,
                access_check: false,
            },
            local: LocalConfig {
                root: members.clone(),
                ports: 21_420..=21_439,
                host: "127.0.0.1".parse()?,
                advertised_host: Some("localhost".into()),
                cgroup: None,
                local_users: None,
                log_writer: None,
            },
        })),
        sandboxes: None,
        storage_root: None,
        samples_dir: None,
        mcp_spool_dir: None,
        admission: Admission::default(),
        backup: platformd::backup::targets::BackupSettings::default(),
        jobs: JobSettings::default(),
        mail: MailSettings::default(),
        compute: Default::default(),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
        root_key: None,
        limits: Default::default(),
    };
    let args = parse_args(["--print-link".to_owned()])?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    init::run(&db.store, &args, &console_url, &mut stdout, &mut stderr).await?;
    let link = String::from_utf8(stdout)?;

    let (stop, stopped) = oneshot::channel::<()>();
    let serving = tokio::spawn(start(&config).await?.run(async move {
        let _ = stopped.await;
    }));
    let browser = tokio::time::timeout(
        Duration::from_secs(420),
        Command::new(console.join("scripts/e2e-container.sh"))
            .env("KRISHIV_E2E_SETUP_LINK", link.trim_end())
            .kill_on_drop(true)
            .status(),
    )
    .await;
    let _ = stop.send(());
    let served = tokio::time::timeout(Duration::from_secs(30), serving).await;
    end_members(&members);
    assert!(browser??.success(), "the browser test failed (above)");
    served???;
    Ok(())
}
