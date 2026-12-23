// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The worker's side of `backup_schedule` and `backups`, on one connection of the cross-organization role held for
//! the worker's life. The connection carries the lock that keeps a second worker out, so an error on it ends the
//! worker: it cannot know then whether it is still the only one.

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_backup::Why;
use krishiv_platform_jobs::cron::Schedule;
use krishiv_platform_store::roles::Role;
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection, PgConnection, Postgres, Transaction};
use uuid::Uuid;

/// The session lock of the one worker (`krbackup` in ASCII).
pub(super) const WORKER_LOCK: i64 = 0x6b72_6261_636b_7570;
/// Whether a session holds the lock `$1` ([`WORKER_LOCK`]): a worker is there. Any role may read it.
pub(super) const WORKER_IS_THERE: &str = "SELECT EXISTS (SELECT FROM pg_locks l JOIN pg_database d ON d.oid = l.database
    WHERE d.datname = current_database() AND l.locktype = 'advisory' AND l.objsubid = 1 AND l.granted
      AND l.classid::bigint = $1 >> 32 AND l.objid::bigint = $1 & 4294967295)";
/// Where the installation's id is kept; `backup init` makes it.
pub const INSTALLATION_ID_KEY: &str = "backup.installation_id";
/// Where the fingerprint of the present keys is kept ([`krishiv_platform_backup::Fingerprint`]).
pub const KEYS_FINGERPRINT_KEY: &str = "backup.keys_fingerprint";
/// Where the fingerprint of the install authority in the newest kit is kept. Another one than the install's now means
/// that the kit is out of date.
pub const KIT_AUTHORITY_KEY: &str = "backup.kit_authority_sha256";
/// How long a schedule whose next time cannot be told waits before it is tried again.
const UNREADABLE_SCHEDULE_WAIT: SignedDuration = SignedDuration::from_hours(24);

/// Why a backup failed, in the words of the table and the API. The detail is in the worker's log only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The store does not answer.
    TargetUnreachable,
    /// The store answers and refuses.
    TargetRefused,
    /// `pg_dump` or a read of the database failed.
    DumpFailed,
    /// The store has no room.
    DiskFull,
    /// The worker stopped while it ran.
    Interrupted,
    /// It took too long.
    Timeout,
}

impl Reason {
    /// The word of the table.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TargetUnreachable => "target_unreachable",
            Self::TargetRefused => "target_refused",
            Self::DumpFailed => "dump_failed",
            Self::DiskFull => "disk_full",
            Self::Interrupted => "interrupted",
            Self::Timeout => "timeout",
        }
    }
}

/// What the database has of the newest kit. Neither is secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    /// The keys' fingerprint.
    pub keys_fingerprint: String,
    /// The fingerprint of the install authority in the kit.
    pub authority_fingerprint: String,
}

/// Whether the role `pg_dump` runs as can be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupRole {
    /// It is there and can log in.
    Ready,
    /// It is there without a login, as the bootstrap makes it.
    NoLogin,
    /// It is not there: an older install, or a database admin that may not make it.
    Absent,
}

/// A backup the worker has claimed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    /// Its id.
    pub id: Uuid,
    /// The name of its target.
    pub target: String,
    /// Why it was asked for.
    pub why: Why,
    /// When it was claimed.
    pub started_at: Timestamp,
}

/// Id, target, whether an upgrade asked for it, and the start in microseconds.
type JobRow = (Uuid, String, bool, i64);

impl Job {
    fn read((id, target, upgrade, started): JobRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id,
            target,
            why: if upgrade { Why::Upgrade } else { Why::Regular },
            started_at: moment(started)?,
        })
    }
}

/// A backup the table has as complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Complete {
    /// Its id.
    pub id: Uuid,
    /// The name of its target.
    pub target: String,
}

/// Where a backup is, for the one who waits for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Queued or running.
    Open,
    /// Complete.
    Complete,
    /// Failed, with the reason's word.
    Failed(String),
}

/// What a tick of the schedule did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    /// Nothing was due.
    No,
    /// A backup was due; one is queued now.
    Queued,
    /// The schedule cannot be read; it is tried again in a day.
    Unreadable,
}

/// The worker's connection.
#[derive(Debug)]
pub struct Ledger {
    conn: PgConnection,
}

fn moment(micros: i64) -> Result<Timestamp, sqlx::Error> {
    Timestamp::from_microsecond(micros).map_err(|e| sqlx::Error::Decode(Box::new(e)))
}

impl Ledger {
    /// Connects.
    ///
    /// # Errors
    /// The database's, or [`sqlx::Error::Configuration`] when the URL is not of the cross-organization role.
    pub async fn connect(options: &PgConnectOptions) -> Result<Self, sqlx::Error> {
        let mut conn = options
            .clone()
            .application_name("krishiv-backup-worker")
            .connect()
            .await?;
        let user: String = sqlx::query_scalar("SELECT session_user::text")
            .fetch_one(&mut conn)
            .await?;
        if user != Role::CrossOrg.name() {
            return Err(sqlx::Error::Configuration(
                format!(
                    "the worker writes as {} and the URL is of another role",
                    Role::CrossOrg.name()
                )
                .into(),
            ));
        }
        Ok(Self { conn })
    }

    /// Takes the worker's lock until the connection ends; `false` when another worker has it.
    ///
    /// # Errors
    /// The database's.
    pub async fn lock(&mut self) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(WORKER_LOCK)
            .fetch_one(&mut self.conn)
            .await
    }

    /// Uses the connection, so that nothing on its way takes it for dead while a long backup runs.
    ///
    /// # Errors
    /// The database's: the lock may be gone.
    pub async fn ping(&mut self) -> Result<(), sqlx::Error> {
        self.conn.ping().await
    }

    /// Whether a worker is there: one holds the lock.
    ///
    /// # Errors
    /// The database's.
    pub async fn worker_is_there(&mut self) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(WORKER_IS_THERE)
            .bind(WORKER_LOCK)
            .fetch_one(&mut self.conn)
            .await
    }

    /// Whether the install is held after a restore; the worker then deletes no backup on its own.
    ///
    /// # Errors
    /// The database's.
    pub async fn held(&mut self) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM restore_epoch WHERE released_at IS NULL)")
            .fetch_one(&mut self.conn)
            .await
    }

    /// The value of a setting of the install.
    ///
    /// # Errors
    /// The database's.
    pub async fn setting(&mut self, key: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT value FROM install_settings WHERE key = $1")
            .bind(key)
            .fetch_optional(&mut self.conn)
            .await
    }

    /// The installation's id, made at the first call and never changed after it.
    ///
    /// # Errors
    /// The database's, or [`sqlx::Error::Decode`] when what is kept is not an id.
    pub async fn installation_id(&mut self) -> Result<Uuid, sqlx::Error> {
        sqlx::query(
            "INSERT INTO install_settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING",
        )
        .bind(INSTALLATION_ID_KEY)
        .bind(Uuid::new_v4().to_string())
        .execute(&mut self.conn)
        .await?;
        let id: String = sqlx::query_scalar("SELECT value FROM install_settings WHERE key = $1")
            .bind(INSTALLATION_ID_KEY)
            .fetch_one(&mut self.conn)
            .await?;
        Uuid::try_parse(&id).map_err(|e| sqlx::Error::Decode(Box::new(e)))
    }

    /// What is recorded of the newest kit; `None` when none was made.
    ///
    /// # Errors
    /// The database's.
    pub async fn recorded_kit(&mut self) -> Result<Option<Recorded>, sqlx::Error> {
        let keys = self.setting(KEYS_FINGERPRINT_KEY).await?;
        let authority = self.setting(KIT_AUTHORITY_KEY).await?;
        Ok(keys
            .zip(authority)
            .map(|(keys_fingerprint, authority_fingerprint)| Recorded {
                keys_fingerprint,
                authority_fingerprint,
            }))
    }

    /// Records the newest kit.
    ///
    /// # Errors
    /// The database's; nothing is recorded then.
    pub async fn record_kit(&mut self, kit: &Recorded) -> Result<(), sqlx::Error> {
        let mut tx = self.conn.begin().await?;
        for (key, value) in [
            (KEYS_FINGERPRINT_KEY, &kit.keys_fingerprint),
            (KIT_AUTHORITY_KEY, &kit.authority_fingerprint),
        ] {
            sqlx::query(
                "INSERT INTO install_settings (key, value) VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE
                 SET value = excluded.value, version = install_settings.version + 1, set_at = now()",
            )
            .bind(key)
            .bind(value)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }

    /// Writes down the authority of a new kit with the same keys. `false`: the recorded keys are others by now, and
    /// nothing was written.
    ///
    /// # Errors
    /// The database's.
    pub async fn renew_kit(&mut self, kit: &Recorded) -> Result<bool, sqlx::Error> {
        let mut tx = self.conn.begin().await?;
        // Locked, so that new keys wait until this is written, and are seen when they came first.
        let same =
            sqlx::query("SELECT FROM install_settings WHERE key = $1 AND value = $2 FOR UPDATE")
                .bind(KEYS_FINGERPRINT_KEY)
                .bind(&kit.keys_fingerprint)
                .fetch_optional(&mut *tx)
                .await?
                .is_some();
        if same {
            sqlx::query(
                "UPDATE install_settings SET value = $2, version = version + 1, set_at = now() WHERE key = $1",
            )
            .bind(KIT_AUTHORITY_KEY)
            .bind(&kit.authority_fingerprint)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(same)
    }

    /// Whether the install has a complete backup.
    ///
    /// # Errors
    /// The database's.
    pub async fn any_complete(&mut self) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM backups WHERE state = 'complete')")
            .fetch_one(&mut self.conn)
            .await
    }

    /// The state of the role `pg_dump` runs as.
    ///
    /// # Errors
    /// The database's.
    pub async fn backup_role(&mut self) -> Result<BackupRole, sqlx::Error> {
        let login: Option<bool> =
            sqlx::query_scalar("SELECT rolcanlogin FROM pg_roles WHERE rolname = $1")
                .bind(Role::Backup.name())
                .fetch_optional(&mut self.conn)
                .await?;
        Ok(match login {
            Some(true) => BackupRole::Ready,
            Some(false) => BackupRole::NoLogin,
            None => BackupRole::Absent,
        })
    }

    /// The backup a worker that is gone left running, if any. Only the holder of the lock may ask.
    ///
    /// # Errors
    /// The database's.
    pub async fn left_running(&mut self) -> Result<Option<Job>, sqlx::Error> {
        let row: Option<JobRow> = sqlx::query_as(
            "SELECT id, target, trigger = 'upgrade', (extract(epoch FROM started_at) * 1000000)::bigint
             FROM backups WHERE state = 'running'",
        )
        .fetch_optional(&mut self.conn)
        .await?;
        row.map(Job::read).transpose()
    }

    /// Queues a backup when the schedule says one is due, and moves the schedule past `now` in the same
    /// transaction: however many times passed, one backup makes up for them. A backup already queued serves. None is
    /// due while the install is held after a restore.
    ///
    /// # Errors
    /// The database's.
    pub async fn queue_due(&mut self, now: Timestamp) -> Result<Due, sqlx::Error> {
        let mut tx = self.conn.begin().await?;
        let due: Option<(String, String, String)> = sqlx::query_as(
            "SELECT cron, timezone, target FROM backup_schedule
             WHERE enabled AND next_at <= $1::text::timestamptz
               AND NOT EXISTS (SELECT 1 FROM restore_epoch WHERE released_at IS NULL) FOR UPDATE",
        )
        .bind(now.to_string())
        .fetch_optional(&mut *tx)
        .await?;
        let Some((cron, timezone, target)) = due else {
            return Ok(Due::No);
        };
        let next = Schedule::parse(&cron, &timezone)
            .ok()
            .and_then(|schedule| schedule.next_after(now))
            .map(|fire| fire.at);
        let at = match next {
            Some(at) => at,
            // An enabled schedule always has a next time, so it gets one it can be tried again at.
            None => now
                .checked_add(UNREADABLE_SCHEDULE_WAIT)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
        };
        sqlx::query("UPDATE backup_schedule SET next_at = $1::text::timestamptz")
            .bind(at.to_string())
            .execute(&mut *tx)
            .await?;
        if next.is_some() {
            sqlx::query(
                "INSERT INTO backups (id, trigger, target) VALUES ($1, 'schedule', $2) ON CONFLICT DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(target)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(if next.is_some() {
            Due::Queued
        } else {
            Due::Unreadable
        })
    }

    /// Queues the backup an upgrade takes before it migrates; `None` when another is queued or running.
    ///
    /// # Errors
    /// The database's.
    pub async fn queue_upgrade(&mut self) -> Result<Option<Uuid>, sqlx::Error> {
        sqlx::query_scalar(
            "INSERT INTO backups (id, trigger, target) SELECT $1, 'upgrade', target FROM backup_schedule
             ON CONFLICT DO NOTHING RETURNING id",
        )
        .bind(Uuid::now_v7())
        .fetch_optional(&mut self.conn)
        .await
    }

    /// Where the backup `id` is.
    ///
    /// # Errors
    /// The database's; [`sqlx::Error::RowNotFound`] when there is no such backup.
    pub async fn state(&mut self, id: Uuid) -> Result<State, sqlx::Error> {
        let (state, reason): (String, Option<String>) =
            sqlx::query_as("SELECT state, reason FROM backups WHERE id = $1")
                .bind(id)
                .fetch_one(&mut self.conn)
                .await?;
        Ok(match (state.as_str(), reason) {
            ("complete", _) => State::Complete,
            (_, Some(reason)) => State::Failed(reason),
            _ => State::Open,
        })
    }

    /// Claims the queued backup, if there is one.
    ///
    /// # Errors
    /// The database's.
    pub async fn claim(&mut self, platform_version: &str) -> Result<Option<Job>, sqlx::Error> {
        let row: Option<JobRow> = sqlx::query_as(
            "UPDATE backups SET state = 'running', started_at = clock_timestamp(), platform_version = $1
             WHERE state = 'queued'
             RETURNING id, target, trigger = 'upgrade', (extract(epoch FROM started_at) * 1000000)::bigint",
        )
        .bind(platform_version)
        .fetch_optional(&mut self.conn)
        .await?;
        row.map(Job::read).transpose()
    }

    /// Records that `job` is complete with `size` bytes.
    ///
    /// # Errors
    /// The database's; [`sqlx::Error::RowNotFound`] when it is no longer running.
    pub async fn complete(&mut self, job: &Job, size: u64) -> Result<(), sqlx::Error> {
        let size = i64::try_from(size).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
        self.finish(job, Ok(size)).await
    }

    /// Records that `job` failed.
    ///
    /// # Errors
    /// The database's; [`sqlx::Error::RowNotFound`] when it is no longer running.
    pub async fn fail(&mut self, job: &Job, reason: Reason) -> Result<(), sqlx::Error> {
        self.finish(job, Err(reason)).await
    }

    async fn finish(&mut self, job: &Job, end: Result<i64, Reason>) -> Result<(), sqlx::Error> {
        let (state, outcome) = match end {
            Ok(_) => ("complete", "allowed"),
            Err(_) => ("failed", "failed"),
        };
        let reason = end.err().map(Reason::as_str);
        let mut tx = self.conn.begin().await?;
        sqlx::query_scalar::<_, Uuid>(
            "UPDATE backups SET state = $2, finished_at = clock_timestamp(), size_bytes = $3, reason = $4
             WHERE id = $1 AND state = 'running' RETURNING id",
        )
        .bind(job.id)
        .bind(state)
        .bind(end.ok())
        .bind(reason)
        .fetch_one(&mut *tx)
        .await?;
        audit(
            &mut tx,
            "backup.finish",
            job.id,
            &job.target,
            outcome,
            reason,
        )
        .await?;
        tx.commit().await
    }

    /// Every backup the table has as complete. Whether it is one, only its manifest says.
    ///
    /// # Errors
    /// The database's.
    pub async fn complete_ones(&mut self) -> Result<Vec<Complete>, sqlx::Error> {
        let rows: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT id, target FROM backups WHERE state = 'complete'")
                .fetch_all(&mut self.conn)
                .await?;
        Ok(rows
            .into_iter()
            .map(|(id, target)| Complete { id, target })
            .collect())
    }

    /// The newest backups the table has as failed after a start. A store may have taken the manifest of one after all.
    ///
    /// # Errors
    /// The database's.
    pub async fn failed_ones(&mut self) -> Result<Vec<Complete>, sqlx::Error> {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, target FROM backups
             WHERE state = 'failed' AND started_at IS NOT NULL AND platform_version IS NOT NULL
             ORDER BY requested_at DESC, id DESC LIMIT 100",
        )
        .fetch_all(&mut self.conn)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, target)| Complete { id, target })
            .collect())
    }

    /// Records that a failed backup is complete after all, with `size` bytes; `false` when it is not failed any more.
    ///
    /// # Errors
    /// The database's.
    pub async fn complete_late(
        &mut self,
        backup: &Complete,
        size: u64,
    ) -> Result<bool, sqlx::Error> {
        let size = i64::try_from(size).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
        let mut tx = self.conn.begin().await?;
        let found: Option<Uuid> = sqlx::query_scalar(
            "UPDATE backups SET state = 'complete', size_bytes = $2, reason = NULL
             WHERE id = $1 AND state = 'failed' AND started_at IS NOT NULL AND platform_version IS NOT NULL
             RETURNING id",
        )
        .bind(backup.id)
        .bind(size)
        .fetch_optional(&mut *tx)
        .await?;
        if found.is_none() {
            return Ok(false);
        }
        audit(
            &mut tx,
            "backup.finish",
            backup.id,
            &backup.target,
            "allowed",
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// How many backups the schedule says to keep.
    ///
    /// # Errors
    /// The database's.
    pub async fn keep(&mut self) -> Result<u32, sqlx::Error> {
        let keep: i32 = sqlx::query_scalar("SELECT keep FROM backup_schedule")
            .fetch_one(&mut self.conn)
            .await?;
        // The table keeps it between 1 and 90.
        Ok(u32::try_from(keep).unwrap_or(u32::MAX))
    }

    /// Takes a complete backup off the list, once its files are gone.
    ///
    /// # Errors
    /// The database's.
    pub async fn forget(&mut self, backup: &Complete) -> Result<(), sqlx::Error> {
        let mut tx = self.conn.begin().await?;
        sqlx::query("DELETE FROM backups WHERE id = $1 AND state = 'complete'")
            .bind(backup.id)
            .execute(&mut *tx)
            .await?;
        audit(
            &mut tx,
            "backup.expire",
            backup.id,
            &backup.target,
            "allowed",
            None,
        )
        .await?;
        tx.commit().await
    }
}

impl Ledger {
    /// Notes that the complete backup `id` was restored and found whole. Nothing when this install has no such one.
    ///
    /// # Errors
    /// The database's.
    pub async fn verified(&mut self, id: Uuid) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE backups SET verified_at = clock_timestamp() WHERE id = $1 AND state = 'complete'",
        )
        .bind(id)
        .execute(&mut self.conn)
        .await?;
        Ok(())
    }

    /// In a freshly restored database: the backup `id` it came from, which its own dump has as unfinished, is
    /// complete, and the restore is on the audit list. `false` when the database does not know that backup.
    ///
    /// # Errors
    /// The database's.
    pub async fn restored(
        &mut self,
        id: Uuid,
        version: &str,
        size: i64,
    ) -> Result<bool, sqlx::Error> {
        let mut tx = self.conn.begin().await?;
        let target: Option<String> = sqlx::query_scalar(
            "UPDATE backups SET state = 'complete', reason = NULL, size_bytes = $2, platform_version = $3,
                 finished_at = greatest(finished_at, started_at), verified_at = clock_timestamp()
             WHERE id = $1 AND started_at IS NOT NULL RETURNING target",
        )
        .bind(id)
        .bind(size)
        .bind(version)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(target) = target else {
            return Ok(false);
        };
        audit(&mut tx, "backup.restore", id, &target, "allowed", None).await?;
        tx.commit().await?;
        Ok(true)
    }
}

/// One row of the install's audit list, in the transaction of what it tells.
async fn audit(
    tx: &mut Transaction<'_, Postgres>,
    action: &str,
    backup: Uuid,
    target: &str,
    outcome: &str,
    reason: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO install_audit_records (at, id, source, action, object_kind, object_id, outcome, reason_class,
             details)
         VALUES (clock_timestamp(), $1, 'platform', $2, 'backup', $3, $4, $5, jsonb_build_object('target', $6::text))",
    )
    .bind(Uuid::now_v7())
    .bind(action)
    .bind(backup.to_string())
    .bind(outcome)
    .bind(reason)
    .bind(target)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
