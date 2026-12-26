// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The renewal of the install authority's issuing certificates as `serve` runs it (HQ1-2c): who sees the renewed
//! certificates, the record written from the state, and a failure's metric. The authorities here are made in the
//! past, so their issuing certificates are near (or past) their end now. Also the install root file a read writes.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use krishiv_platform_identity::authority::{Authority, ISSUER_LIFE, LOCK_FILE, LOCK_WAIT};
use krishiv_platform_store::install::init_identity;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use platformd::install_authority::InstallAuthority;
use platformd::serve::ServeError;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A renewal record: program and server certificate, whether it has the new and the previous end.
type Renewal = (Option<String>, Option<String>, bool, bool);

const DAY: Duration = Duration::from_secs(24 * 3600);

/// An install with a recorded authority whose issuing certificates have `left` days to go (negative: ended).
struct Install {
    db: TestDb,
    base: PathBuf,
    dir: PathBuf,
    id: String,
    made: Authority,
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

impl Install {
    async fn new(age: Duration) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let base = std::env::temp_dir().join(format!("platformd-renewal-{}", Uuid::new_v4()));
        std::fs::create_dir(&base)?;
        let dir = base.join("authority");
        let mut tx = db.store.cross_organization().await?;
        let id = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None)
            .await?
            .org_id
            .to_string();
        tx.commit().await?;
        let (made, _) = Authority::load_or_create(&dir, &id, SystemTime::now() - age)?;
        let mut admin = db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO install_settings (key, value, set_by) VALUES ('install_authority.root_sha256', $1, 'test')",
        )
        .bind(made.root_sha256()?)
        .execute(&mut admin)
        .await?;
        Ok(Self {
            db,
            base,
            dir,
            id,
            made,
        })
    }

    /// One `platformd`'s view of the authority, with its metrics.
    fn process(&self) -> (InstallAuthority, Arc<Metrics>) {
        let metrics = Arc::new(Metrics::new());
        (
            InstallAuthority::new(
                self.db.store.clone(),
                self.dir.clone(),
                Arc::clone(&metrics),
            ),
            metrics,
        )
    }

    /// The renewal records: the two certificates named, and whether the new and the previous end are there.
    async fn records(&self) -> Result<Vec<Renewal>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_as(
            "SELECT details->>'program_ca_sha256', details->>'server_ca_sha256', details ? 'not_after', details ? 'previous_not_after' \
             FROM install_audit_records WHERE action = 'install_authority.renew' AND object_id = $1 ORDER BY at, id",
        )
        .bind(&self.id)
        .fetch_all(&mut admin)
        .await?)
    }

    fn in_file(&self) -> Result<Authority, Box<dyn Error>> {
        Ok(Authority::open(&self.dir, &self.id, SystemTime::now())?)
    }
}

/// Stands in for a read-only mount (the tests may run as root, which no mode stops): the lock cannot be opened.
fn block_lock(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir(dir.join(LOCK_FILE))
}

#[tokio::test]
async fn a_renewal_reaches_every_holder_and_process_with_one_record() -> TestResult {
    let install = Install::new(ISSUER_LIFE - 10 * DAY).await?;
    let (one, _) = install.process();
    let (two, _) = install.process();
    // A certificate taken before the renewal, as the compute loop holds it.
    let held = one.statements_certificate().await?.ok_or("none")?;
    let other = two.statements_certificate().await?.ok_or("none")?;
    let managers = [
        one.manager_certificate().await?.ok_or("none")?,
        two.manager_certificate().await?.ok_or("none")?,
    ];
    assert_eq!(
        held.authority().program_ca_pem(),
        install.made.program_ca_pem()
    );

    let (a, b) = tokio::join!(one.renew(LOCK_WAIT), two.renew(LOCK_WAIT));
    a?;
    b?;
    let renewed = install.in_file()?;
    assert!(renewed.is_renewed());
    assert_eq!(renewed.root_sha256()?, install.made.root_sha256()?);
    for certificate in [&held, &other] {
        assert_eq!(
            certificate.authority().program_ca_pem(),
            renewed.program_ca_pem()
        );
    }
    for manager in &managers {
        assert_eq!(
            manager.authority().program_ca_pem(),
            renewed.program_ca_pem()
        );
    }
    let named = vec![(
        Some(renewed.program_ca_sha256()?),
        Some(renewed.server_ca_sha256()?),
        true,
        true,
    )];
    assert_eq!(install.records().await?, named);

    // The next hour's run: not due, recorded already.
    one.renew(LOCK_WAIT).await?;
    assert_eq!(
        install.in_file()?.program_ca_pem(),
        renewed.program_ca_pem()
    );
    assert_eq!(install.records().await?, named);
    Ok(())
}

#[tokio::test]
async fn a_renewal_by_another_process_is_read_and_a_lost_record_is_written_at_the_next_run()
-> TestResult {
    let install = Install::new(ISSUER_LIFE - 10 * DAY).await?;
    let (process, metrics) = install.process();
    let held = process.statements_certificate().await?.ok_or("none")?;
    // A process that renewed and stopped before its record.
    let root = install.made.root_sha256()?;
    let (renewed, did) = Authority::renew(
        &install.dir,
        &install.id,
        &root,
        SystemTime::now(),
        LOCK_WAIT,
    )?;
    assert!(did.is_some());

    process.refresh().await?;
    assert_eq!(held.authority().program_ca_pem(), renewed.program_ca_pem());
    assert!(
        install.records().await?.is_empty(),
        "a read records nothing"
    );
    let end = renewed
        .issuers_not_after()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_secs();
    assert!(
        metrics
            .render()
            .contains(&format!("issuers_not_after_seconds {end}"))
    );

    // Nothing here knows the old end any more, so the record leaves it out.
    process.renew(LOCK_WAIT).await?;
    assert_eq!(
        install.records().await?,
        vec![(
            Some(renewed.program_ca_sha256()?),
            Some(renewed.server_ca_sha256()?),
            true,
            false
        )]
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_renewal_is_counted_at_once_and_leaves_the_authority_in_use() -> TestResult {
    let install = Install::new(ISSUER_LIFE - 10 * DAY).await?;
    let (process, metrics) = install.process();
    let held = process.statements_certificate().await?.ok_or("none")?;
    block_lock(&install.dir)?;
    process.renew_reported(LOCK_WAIT).await;
    assert!(
        metrics
            .render()
            .contains("renewal_failures_total{result=\"io\"} 1"),
        "{}",
        metrics.render()
    );
    assert!(held.current(SystemTime::now()).is_ok());
    assert_eq!(
        held.authority().program_ca_pem(),
        install.made.program_ca_pem()
    );
    assert!(install.records().await?.is_empty());

    // The cause is gone, but another process holds the lock.
    std::fs::remove_dir(install.dir.join(LOCK_FILE))?;
    let lock = std::fs::File::create(install.dir.join(LOCK_FILE))?;
    lock.lock()?;
    process.renew_reported(Duration::from_millis(100)).await;
    assert!(
        metrics
            .render()
            .contains("renewal_failures_total{result=\"lock_timeout\"} 1")
    );
    drop(lock);
    process.renew(LOCK_WAIT).await?;
    assert!(held.authority().is_renewed());
    Ok(())
}

#[tokio::test]
async fn a_new_authority_is_neither_renewed_nor_recorded_and_another_root_is_refused() -> TestResult
{
    let install = Install::new(Duration::ZERO).await?;
    let (process, metrics) = install.process();
    process.renew(LOCK_WAIT).await?;
    assert!(!install.in_file()?.is_renewed());
    assert!(install.records().await?.is_empty());

    let held = process.statements_certificate().await?.ok_or("none")?;
    let other = install.base.join("other");
    let (_foreign, _) =
        Authority::load_or_create(&other, &install.id, SystemTime::now() - ISSUER_LIFE + DAY)?;
    let file = install.dir.join("keys.json");
    std::fs::copy(other.join("keys.json"), &file)?;
    let before = std::fs::read(&file)?;
    process.renew_reported(LOCK_WAIT).await;
    assert!(
        metrics
            .render()
            .contains("renewal_failures_total{result=\"mismatch\"} 1")
    );
    assert!(process.refresh().await.is_err());
    assert_eq!(std::fs::read(&file)?, before);
    assert_eq!(
        held.authority().program_ca_pem(),
        install.made.program_ca_pem()
    );
    Ok(())
}

#[tokio::test]
async fn ended_issuing_certificates_are_renewed_by_the_kept_work_and_then_read() -> TestResult {
    let install = Install::new(ISSUER_LIFE + 5 * DAY).await?;
    let (process, _) = install.process();
    let refused = process.statements_certificate().await;
    assert!(
        matches!(&refused, Err(ServeError::Authority(e)) if e.is_renewable_issuer()),
        "{refused:?}"
    );

    // The housekeeping step only asks; `keep` renews.
    let work = process.renewal_work();
    let mut tx = install.db.store.cross_organization().await?;
    work.run(&mut tx, jiff::Timestamp::now()).await?;
    tx.commit().await?;
    let done = async {
        for _ in 0..200 {
            if matches!(install.records().await.as_deref(), Ok([_])) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    process.keep(done).await;
    assert_eq!(install.records().await?.len(), 1);
    let certificate = process.statements_certificate().await?.ok_or("none")?;
    assert!(certificate.authority().is_renewed());
    Ok(())
}

#[tokio::test]
async fn a_clock_far_from_the_databases_signs_nothing() -> TestResult {
    let install = Install::new(ISSUER_LIFE - 10 * DAY).await?;
    let (process, metrics) = install.process();
    let held = process.statements_certificate().await?.ok_or("none")?;
    let before = std::fs::read(install.dir.join("keys.json"))?;
    let hour = Duration::from_secs(3600);
    // Ahead by a year and by a little over the bound, and behind.
    let now = SystemTime::now();
    for wrong in [now + ISSUER_LIFE, now + 2 * hour, now - 2 * hour] {
        let refused = process.renew_at(wrong, LOCK_WAIT).await;
        assert!(
            matches!(&refused, Err(ServeError::AuthorityClock { off }) if *off > hour),
            "{refused:?}"
        );
    }
    assert_eq!(std::fs::read(install.dir.join("keys.json"))?, before);
    assert!(!held.authority().is_renewed());
    assert!(install.records().await?.is_empty());
    assert!(!metrics.render().contains("renewal_failures_total{"));

    // Within the bound it signs.
    process
        .renew_at(SystemTime::now() + hour / 2, LOCK_WAIT)
        .await?;
    assert!(held.authority().is_renewed());

    // A wrong clock with nothing due is no failure.
    process
        .renew_at(SystemTime::now() + 2 * hour, LOCK_WAIT)
        .await?;
    Ok(())
}

#[tokio::test]
async fn certificates_signed_by_a_clock_that_was_ahead_are_signed_again_without_the_hourly_work()
-> TestResult {
    let install = Install::new(ISSUER_LIFE - 10 * DAY).await?;
    let (running, _) = install.process();
    let held = running.statements_certificate().await?.ok_or("none")?;
    // The database was on the same machine, so no guard saw that its clock was a year ahead.
    let root = install.made.root_sha256()?;
    let (early, did) = Authority::renew(
        &install.dir,
        &install.id,
        &root,
        SystemTime::now() + ISSUER_LIFE,
        LOCK_WAIT,
    )?;
    assert!(did.is_some());
    let (starting, _) = install.process();
    let refused = starting.statements_certificate().await;
    assert!(
        matches!(&refused, Err(ServeError::Authority(e)) if e.is_renewable_issuer()),
        "{refused:?}"
    );

    running.refresh_reported(LOCK_WAIT).await;
    let renewed = install.in_file()?;
    assert_ne!(renewed.program_ca_pem(), early.program_ca_pem());
    assert_eq!(held.authority().program_ca_pem(), renewed.program_ca_pem());
    assert_eq!(install.records().await?.len(), 1);
    assert!(starting.statements_certificate().await?.is_some());
    Ok(())
}

#[tokio::test]
async fn a_read_renews_certificates_near_their_end_without_the_hourly_work() -> TestResult {
    let install = Install::new(ISSUER_LIFE - 10 * DAY).await?;
    let (process, _) = install.process();
    let held = process.statements_certificate().await?.ok_or("none")?;
    process.refresh_reported(LOCK_WAIT).await;
    let renewed = install.in_file()?;
    assert!(renewed.is_renewed());
    assert_eq!(held.authority().program_ca_pem(), renewed.program_ca_pem());
    assert_eq!(install.records().await?.len(), 1);

    // Not due any more: the next read signs and records nothing.
    process.refresh_reported(LOCK_WAIT).await;
    assert_eq!(
        install.in_file()?.program_ca_pem(),
        renewed.program_ca_pem()
    );
    assert_eq!(install.records().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_process_that_holds_no_authority_renews_at_its_next_read() -> TestResult {
    let install = Install::new(ISSUER_LIFE + 5 * DAY).await?;
    let (process, _) = install.process();
    process.refresh_reported(LOCK_WAIT).await;
    assert!(install.in_file()?.is_renewed());
    assert!(process.statements_certificate().await?.is_some());
    Ok(())
}

#[tokio::test]
async fn a_record_that_is_not_written_is_its_own_failure() -> TestResult {
    let install = Install::new(ISSUER_LIFE - 10 * DAY).await?;
    let (process, metrics) = install.process();
    let held = process.statements_certificate().await?.ok_or("none")?;
    let mut admin = install.db.connect_admin().await?;
    sqlx::raw_sql("ALTER TABLE install_audit_records ADD CONSTRAINT no_renewal CHECK (action <> 'install_authority.renew') NOT VALID")
        .execute(&mut admin)
        .await?;
    process.renew_reported(LOCK_WAIT).await;
    assert!(held.authority().is_renewed(), "renewed all the same");
    let text = metrics.render();
    assert!(
        text.contains("renewal_failures_total{result=\"record\"} 1"),
        "{text}"
    );

    sqlx::raw_sql("ALTER TABLE install_audit_records DROP CONSTRAINT no_renewal")
        .execute(&mut admin)
        .await?;
    process.renew(LOCK_WAIT).await?;
    assert_eq!(install.records().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_read_writes_the_root_file_whole_and_a_failed_write_is_tried_again() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let install = Install::new(Duration::ZERO).await?;
    let shared = install.base.join("shared");
    let root = shared.join("root.pem");
    let (process, _) = install.process();
    let process = process.with_root_file(Some(root.clone()));
    // No directory yet: the read fails and nothing is held.
    assert!(matches!(
        process.certificates().await,
        Err(ServeError::Serve(_))
    ));
    assert!(process.held_issuers_not_after().is_none());

    std::fs::create_dir(&shared)?;
    // A read-only file from an earlier start and one left by a stopped write.
    for stale in [&root, &shared.join(".root.pem.tmp")] {
        std::fs::write(stale, "stale")?;
        std::fs::set_permissions(stale, std::fs::Permissions::from_mode(0o444))?;
    }
    process.certificates().await?.ok_or("none")?;
    assert_eq!(std::fs::read_to_string(&root)?, install.made.root_pem());
    assert_eq!(
        std::fs::metadata(&root)?.permissions().mode() & 0o777,
        0o444
    );
    assert_eq!(std::fs::read_dir(&shared)?.count(), 1);
    Ok(())
}
