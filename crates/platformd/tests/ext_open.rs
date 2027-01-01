// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The open edition passes [`platformd::ext::tenancy_suite`], and so does [`OneWorkspace`].

use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;

use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::Extensions;
use platformd::ext::{OneWorkspace, tenancy_suite};
use platformd::serve::ServeConfig;
use platformd::settings_file::{JobSettings, MailSettings};

fn config(db: &TestDb) -> Result<ServeConfig, Box<dyn Error>> {
    let any: SocketAddr = "127.0.0.1:0".parse()?;
    Ok(ServeConfig {
        app: db.options(Role::App),
        cross_org: db.options(Role::CrossOrg),
        position: db.options(Role::Position),
        housekeeping: db.options(Role::Housekeeping),
        public: any,
        ops: any,
        object_store: None,
        console_dir: None,
        forwarded: None,
        console_url: "https://console.krishiv.test".to_owned(),
        programs_socket: None,
        compute_internal: None,
        programs_tls: None,
        router: None,
        external_uid: None,
        authority_dir: None,
        root_key: None,
        computes: None,
        storage_root: None,
        samples_dir: None,
        mcp_spool_dir: None,
        sandboxes: None,
        admission: Admission::default(),
        backup: platformd::backup::targets::BackupSettings::default(),
        limits: RequestLimits::default(),
        jobs: JobSettings::default(),
        mail: MailSettings::default(),
        compute: Default::default(),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
    })
}

#[tokio::test]
async fn the_open_extensions_pass_the_suite() -> Result<(), Box<dyn Error>> {
    let db = TestDb::new().await?;
    tenancy_suite(&config(&db)?, Extensions::open).await?;
    Ok(())
}

#[tokio::test]
async fn one_workspace_passes_the_suite() -> Result<(), Box<dyn Error>> {
    let db = TestDb::new().await?;
    tenancy_suite(&config(&db)?, || Extensions {
        tenancy: Arc::new(OneWorkspace),
        events: None,
    })
    .await?;
    Ok(())
}
