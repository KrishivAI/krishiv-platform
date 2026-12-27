// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd backup init` and `backup kit`: what they print, what the database keeps, and when they refuse.

use std::error::Error;

use krishiv_platform_backup::{Kit, WorkerKeys};
use krishiv_platform_identity::authority::KEYS_FILE;
use krishiv_platform_store::install::init_identity;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::backup::db::{
    INSTALLATION_ID_KEY, KEYS_FINGERPRINT_KEY, KIT_AUTHORITY_KEY, Ledger, Recorded,
};
use platformd::backup::init::{init, kit};
use platformd::serve::{APP_URL_FILE, AUTHORITY_DIR, XORG_URL_FILE};
use sqlx::{ConnectOptions as _, PgConnection};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Host {
    db: TestDb,
    admin: PgConnection,
    files: tempfile::TempDir,
}

impl Host {
    /// A database without a first admin.
    async fn new(db: TestDb) -> Result<Self, Box<dyn Error>> {
        let files = tempfile::tempdir()?;
        for (name, role) in [("app", Role::App), ("xorg", Role::CrossOrg)] {
            let url = db.options(role).to_url_lossy().to_string();
            std::fs::write(files.path().join(name), url)?;
        }
        Ok(Self {
            admin: db.connect_admin().await?,
            db,
            files,
        })
    }

    /// The first admin's set-up, as far as the authority needs it.
    async fn set_up(&self) -> TestResult {
        let mut tx = self.db.store.cross_organization().await?;
        init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The environment of the container the commands run in.
    fn var(&self) -> impl Fn(&str) -> Option<String> + '_ {
        |name| {
            let file = match name {
                APP_URL_FILE => "app",
                XORG_URL_FILE => "xorg",
                AUTHORITY_DIR => "authority",
                _ => return None,
            };
            Some(self.files.path().join(file).display().to_string())
        }
    }

    async fn setting(&mut self, key: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT value FROM install_settings WHERE key = $1")
            .bind(key)
            .fetch_optional(&mut self.admin)
            .await
    }

    async fn now(&mut self) -> Result<String, sqlx::Error> {
        sqlx::query_scalar("SELECT now()::text")
            .fetch_one(&mut self.admin)
            .await
    }

    /// Whether the schedule is on, and whether its next time is within a day after `since`. Not after now: that time
    /// may just have passed.
    async fn schedule(&mut self, since: &str) -> Result<(bool, Option<bool>), sqlx::Error> {
        sqlx::query_as(
            "SELECT enabled, next_at > $1::text::timestamptz AND next_at <= now() + interval '1 day'
             FROM backup_schedule",
        )
        .bind(since)
        .fetch_one(&mut self.admin)
        .await
    }

    async fn a_complete_backup(&mut self) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO backups (id, state, trigger, target, started_at, finished_at, size_bytes, platform_version)
             VALUES ($1, 'complete', 'schedule', 'install', now(), now(), 1, '0.3.0')",
        )
        .bind(Uuid::now_v7())
        .execute(&mut self.admin)
        .await?;
        Ok(())
    }
}

/// The message of a refusal.
fn refusal<T>(result: Result<T, platformd::serve::ServeError>) -> Result<String, Box<dyn Error>> {
    match result {
        Ok(_) => Err("it was not refused".into()),
        Err(e) => Ok(e.to_string()),
    }
}

#[tokio::test]
async fn init_prints_a_pair_that_belongs_together_and_records_no_secret() -> TestResult {
    let mut host = Host::new(TestDb::new().await?).await?;
    let early = refusal(init(host.var(), false).await)?;
    assert!(early.contains("no first admin yet"), "{early}");
    host.set_up().await?;

    let keys = init(host.var(), false).await?;
    assert!(
        !keys.worker.contains(&b'\n'),
        "the worker's key is one line"
    );
    let worker = WorkerKeys::parse(&keys.worker)?;
    let made = Kit::parse(&keys.kit)?;
    assert_eq!(worker.fingerprint(), *made.fingerprint());
    let id = made.installation_id().to_string();
    assert_eq!(host.setting(INSTALLATION_ID_KEY).await?, Some(id.clone()));
    assert_eq!(
        host.setting(KEYS_FINGERPRINT_KEY).await?.as_deref(),
        Some(made.fingerprint().as_str())
    );
    let root = host.setting("install_authority.root_sha256").await?;
    assert_eq!(host.setting(KIT_AUTHORITY_KEY).await?, root);
    assert_eq!(root.as_deref(), Some(made.authority_fingerprint()));
    let kept = std::fs::read(host.files.path().join("authority").join(KEYS_FILE))?;
    assert_eq!(made.authority().collect::<Vec<_>>(), [(KEYS_FILE, &*kept)]);

    // A set-up that stopped half way is run again: the same install, another pair.
    let again = Kit::parse(&init(host.var(), false).await?.kit)?;
    assert_eq!(again.installation_id().to_string(), id);
    assert_ne!(again.fingerprint(), made.fingerprint());
    Ok(())
}

#[tokio::test]
async fn new_keys_after_a_backup_are_made_only_when_asked_for() -> TestResult {
    let mut host = Host::new(TestDb::new().await?).await?;
    host.set_up().await?;
    let first = Kit::parse(&init(host.var(), false).await?.kit)?;
    host.a_complete_backup().await?;

    let refused = refusal(init(host.var(), false).await)?;
    assert!(refused.contains("--replace"), "{refused}");
    assert_eq!(
        host.setting(KEYS_FINGERPRINT_KEY).await?.as_deref(),
        Some(first.fingerprint().as_str()),
        "a refusal changes nothing"
    );

    let second = Kit::parse(&init(host.var(), true).await?.kit)?;
    assert_eq!(second.installation_id(), first.installation_id());
    assert_ne!(second.fingerprint(), first.fingerprint());
    Ok(())
}

#[tokio::test]
async fn a_new_kit_has_the_present_authority_and_the_same_keys() -> TestResult {
    let mut host = Host::new(TestDb::new().await?).await?;
    host.set_up().await?;
    let old = init(host.var(), false).await?.kit;
    let before = Kit::parse(&old)?;

    // The kit was made with an authority the install no longer has.
    sqlx::query("UPDATE install_settings SET value = 'another' WHERE key = $1")
        .bind(KIT_AUTHORITY_KEY)
        .execute(&mut host.admin)
        .await?;
    let after = Kit::parse(&kit(host.var(), &old).await?)?;
    assert_eq!(after.fingerprint(), before.fingerprint());
    assert_eq!(after.installation_id(), before.installation_id());
    assert_eq!(
        host.setting(KIT_AUTHORITY_KEY).await?.as_deref(),
        Some(after.authority_fingerprint())
    );
    Ok(())
}

#[tokio::test]
async fn a_kit_of_keys_replaced_meanwhile_is_not_recorded() -> TestResult {
    let mut host = Host::new(TestDb::new().await?).await?;
    host.set_up().await?;
    init(host.var(), false).await?;
    let before = host.setting(KIT_AUTHORITY_KEY).await?;

    let mut ledger = Ledger::connect(&host.db.options(Role::CrossOrg)).await?;
    let renewed = ledger
        .renew_kit(&Recorded {
            keys_fingerprint: "of the keys before".to_owned(),
            authority_fingerprint: "another".to_owned(),
        })
        .await?;
    assert!(!renewed);
    assert_eq!(host.setting(KIT_AUTHORITY_KEY).await?, before);
    Ok(())
}

#[tokio::test]
async fn a_kit_of_other_keys_or_of_another_install_is_refused() -> TestResult {
    let host = Host::new(TestDb::new().await?).await?;
    host.set_up().await?;
    let replaced = init(host.var(), false).await?.kit;
    init(host.var(), true).await?;
    let said = refusal(kit(host.var(), &replaced).await)?;
    assert!(said.contains("has replaced"), "{said}");
    assert!(kit(host.var(), b"not a kit").await.is_err());

    // One `TestDb` at a time: a second one waits for good once `altering_roles` queues behind the first.
    drop(host);
    let other = Host::new(TestDb::new().await?).await?;
    other.set_up().await?;
    let said = refusal(kit(other.var(), &replaced).await)?;
    assert!(said.contains("backup init"), "{said}");
    init(other.var(), false).await?;
    let said = refusal(kit(other.var(), &replaced).await)?;
    assert!(said.contains("another install"), "{said}");
    Ok(())
}

#[tokio::test]
async fn a_backup_role_that_cannot_log_in_is_named() -> TestResult {
    let mut host = Host::new(TestDb::altering_roles().await?).await?;
    host.set_up().await?;
    let mut ledger = Ledger::connect(&host.db.options(Role::CrossOrg)).await?;
    sqlx::query("ALTER ROLE krishiv_platform_backup NOLOGIN")
        .execute(&mut host.admin)
        .await?;
    let refused = init(host.var(), false).await;
    let state = ledger.backup_role().await;
    // Given back before anything can fail: the role is the whole server's.
    sqlx::query("ALTER ROLE krishiv_platform_backup LOGIN")
        .execute(&mut host.admin)
        .await?;
    let said = refusal(refused)?;
    assert!(said.contains("cannot log in"), "{said}");
    assert_eq!(state?, platformd::backup::db::BackupRole::NoLogin);
    assert_eq!(host.setting(KEYS_FINGERPRINT_KEY).await?, None);
    Ok(())
}

#[tokio::test]
async fn the_first_keys_turn_the_schedule_on_and_later_ones_leave_it_alone() -> TestResult {
    let mut host = Host::new(TestDb::new().await?).await?;
    host.set_up().await?;
    let began = host.now().await?;
    assert_eq!(host.schedule(&began).await?, (false, None));
    init(host.var(), false).await?;
    assert_eq!(host.schedule(&began).await?, (true, Some(true)));

    sqlx::query("UPDATE backup_schedule SET enabled = false, next_at = NULL")
        .execute(&mut host.admin)
        .await?;
    init(host.var(), true).await?;
    assert_eq!(
        host.schedule(&began).await?,
        (false, None),
        "the admin turned it off"
    );
    Ok(())
}
