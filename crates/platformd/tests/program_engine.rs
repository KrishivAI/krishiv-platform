// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `serve`'s statement engine over the install authority (HQ1-2b): no call before `init`, the engine built at the
//! first call after it, and an authority that does not read answered as no certificate. Needs Postgres
//! (`KRISHIV_PLATFORM_TEST_DATABASE_URL`).

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_computes::statement_api::{
    CONSOLE_PAGE, NoAnswer, StatementEngine, Submission, Target,
};
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_store::install::init_identity;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use platformd::install_authority::InstallAuthority;
use platformd::program_engine::{Assertions, NO_ENGINE, NO_READ, ProgramEngine};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

fn target() -> Target {
    // Nothing listens on port 1: a built engine's call gets the connection's error, not `NO_ENGINE`.
    Target {
        member_id: Uuid::new_v4(),
        address: "127.0.0.1:1".to_owned(),
        principal: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        operation_id: Uuid::new_v4(),
        mode: krishiv_platform_engine_client::SessionMode::Read,
        engine_handle: None,
        act_as: None,
    }
}

fn no_engine() -> NoAnswer {
    NoAnswer(NO_ENGINE.into())
}

/// A temporary directory, removed when the test ends, passed or not.
struct Base(std::path::PathBuf);

impl Drop for Base {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Base {
    fn new() -> Result<Self, std::io::Error> {
        let base = std::env::temp_dir().join(format!("platformd-engine-{}", Uuid::new_v4()));
        std::fs::create_dir(&base)?;
        Ok(Self(base))
    }

    fn join(&self, name: &str) -> std::path::PathBuf {
        self.0.join(name)
    }
}

#[tokio::test]
async fn no_call_before_init_and_the_engine_is_built_at_the_first_call_after() -> TestResult {
    let db = TestDb::new().await?;
    let base = Base::new()?;
    let authority = Arc::new(InstallAuthority::new(
        db.store.clone(),
        base.join("authority"),
        Arc::new(Metrics::new()),
    ));
    // Signing act-as assertions: with no signer loaded, its calls carry none.
    let engine = ProgramEngine::with(
        Some(Arc::clone(&authority)),
        Duration::from_secs(1),
        Duration::ZERO,
    )
    .signing(Assertions::new(SignerSlot::default()));
    // The same authority with a long retry: its read before `init` is not repeated after it.
    let waiting = ProgramEngine::with(
        Some(Arc::clone(&authority)),
        Duration::from_secs(1),
        Duration::from_secs(3600),
    );
    let target = target();

    // Before `init`: no certificate, no engine, no call.
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await,
        Err(no_engine())
    );
    assert!(format!("{engine:?}").contains("built: false"));
    assert_eq!(waiting.cancel(&target).await.map(|_| ()), Err(no_engine()));

    let mut tx = db.store.cross_organization().await?;
    init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    tx.commit().await?;

    // After it: the engine is built and calls the member (nothing listens there, so no answer, but not "no engine").
    let submission = Submission {
        target: target.clone(),
        text: "SELECT 1".to_owned(),
        catalog: None,
        schema: None,
        parameters: Default::default(),
        trace: None,
    };
    let submitted = engine.submit(&submission).await;
    assert!(
        submitted.as_ref().is_err_and(|e| *e != no_engine()),
        "{submitted:?}"
    );
    assert!(format!("{engine:?}").contains("built: true"));
    assert_eq!(
        waiting.cancel(&target).await.map(|_| ()),
        Err(no_engine()),
        "read again within its retry time"
    );
    assert!(format!("{waiting:?}").contains("built: false"));
    let progress = engine.progress(&target, Duration::ZERO).await;
    assert!(progress.is_err_and(|e| e != no_engine()));
    let cancel = engine.cancel(&target).await;
    assert!(cancel.is_err_and(|e| e != no_engine()));
    let page = engine.page(&target, None, None, CONSOLE_PAGE).await;
    assert!(page.is_err_and(|e| e != no_engine()));
    engine.release(&target).await;
    drop(engine);
    // One that signs nothing is built as well.
    let plain = ProgramEngine::with(
        Some(Arc::clone(&authority)),
        Duration::from_secs(1),
        Duration::ZERO,
    );
    let cancel = plain.cancel(&target).await;
    assert!(cancel.is_err_and(|e| e != no_engine()));
    assert!(format!("{plain:?}").contains("built: true"));

    // Another directory than the recorded authority's: the read fails, every call says so (the log has the
    // cause), the calls before the next read too.
    let elsewhere = Arc::new(InstallAuthority::new(
        db.store.clone(),
        base.join("other"),
        Arc::new(Metrics::new()),
    ));
    let engine = ProgramEngine::new(Some(elsewhere));
    let no_read = NoAnswer(NO_READ.into());
    assert_eq!(
        engine.cancel(&target).await.map(|_| ()),
        Err(no_read.clone())
    );
    assert_eq!(engine.cancel(&target).await.map(|_| ()), Err(no_read));
    assert!(format!("{engine:?}").contains("built: false"));
    Ok(())
}
