// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The part `backup` of the system health: whether backups are set up, taken on time and good, and whether the kit
//! still opens a restored install.
//!
//! An install without backups is `unavailable` with the command that sets them up, so it does not turn the page red.

use jiff::Timestamp;
use krishiv_platform_api::health::{HealthState, PartReason, PartReport};
use krishiv_platform_api::system_health::{SystemPart, SystemPartFuture};
use krishiv_platform_jobs::cron::Schedule;
use krishiv_platform_store::{AUTHORITY_FINGERPRINT_KEY, Store, StoreError};
use sqlx::{AssertSqlSafe, FromRow};
use uuid::Uuid;

use super::db::{KEYS_FINGERPRINT_KEY, KIT_AUTHORITY_KEY, WORKER_IS_THERE, WORKER_LOCK};
use crate::system_health::report;

const NAME: &str = "backup";
const FIX_NOT_SET_UP: &str =
    "run `bin/krishiv-host backup init KIT_FILE` in the install folder on the host";
const FIX_NO_WORKER: &str = "start `platformd backup-worker` on the host";
const FIX_KIT: &str = "the install authority has changed since the backup kit was made: run `platformd backup \
                       kit` on the host and keep the new kit off the machine";
const FIX_FAILED: &str = "the newest backup failed: the backup worker's log on the host says why";
const FIX_OVERDUE: &str = "two scheduled backups were missed since the newest good one: the backup worker's log on \
                           the host says why";

/// The backups, from the two tables and the install's settings.
#[derive(Debug, Clone)]
pub struct BackupPart {
    store: Store,
}

impl BackupPart {
    /// Over `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[derive(Debug, FromRow)]
struct Facts {
    keys: bool,
    worker: bool,
    kit_outdated: bool,
    enabled: bool,
    cron: String,
    timezone: String,
    /// The state of the newest backup that has ended.
    last_state: Option<String>,
    /// When the newest good backup was asked for; before the first one, when the schedule was last changed.
    since: String,
}

impl SystemPart for BackupPart {
    fn name(&self) -> &'static str {
        NAME
    }

    fn read(&self, org_id: Uuid) -> SystemPartFuture {
        let store = self.store.clone();
        Box::pin(async move {
            match facts(&store, org_id).await {
                Ok(facts) => judge(&facts, Timestamp::now()),
                Err(_) => PartReport::unavailable(NAME, PartReason::Error),
            }
            .into()
        })
    }
}

async fn facts(store: &Store, org_id: Uuid) -> Result<Facts, StoreError> {
    let mut tx = store.organization(org_id).await?;
    let sql = format!(
        "SELECT EXISTS (SELECT FROM install_settings WHERE key = $2) AS keys,
                ({WORKER_IS_THERE}) AS worker,
                (SELECT value FROM install_settings WHERE key = $3)
                    IS DISTINCT FROM (SELECT value FROM install_settings WHERE key = $4) AS kit_outdated,
                s.enabled, s.cron, s.timezone,
                (SELECT state FROM backups WHERE state IN ('complete', 'failed')
                     ORDER BY requested_at DESC, id DESC LIMIT 1) AS last_state,
                to_char(COALESCE((SELECT max(requested_at) FROM backups WHERE state = 'complete'), s.updated_at)
                    AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS since
         FROM backup_schedule s"
    );
    let row = sqlx::query_as(AssertSqlSafe(sql))
        .bind(WORKER_LOCK)
        .bind(KEYS_FINGERPRINT_KEY)
        .bind(KIT_AUTHORITY_KEY)
        .bind(AUTHORITY_FINGERPRINT_KEY)
        .fetch_one(&mut *tx)
        .await?;
    Ok(row)
}

/// The most pressing thing first: nothing is taken, the newest failed, too few are taken, the kit is old.
fn judge(facts: &Facts, now: Timestamp) -> PartReport {
    let attention = |reason, fix| report(NAME, HealthState::Attention, Some(reason), Some(fix));
    if !facts.keys {
        report(
            NAME,
            HealthState::Unavailable,
            Some(PartReason::NotConfigured),
            Some(FIX_NOT_SET_UP),
        )
    } else if !facts.worker {
        attention(PartReason::NotRunning, FIX_NO_WORKER)
    } else if facts.last_state.as_deref() == Some("failed") {
        attention(PartReason::Failures, FIX_FAILED)
    } else if overdue(facts, now) {
        attention(PartReason::Overdue, FIX_OVERDUE)
    } else if facts.kit_outdated {
        attention(PartReason::KitOutdated, FIX_KIT)
    } else {
        report(NAME, HealthState::Ok, None, None)
    }
}

/// Whether two scheduled times have passed since the newest good backup. Counting the schedule's own times and not a
/// length of time keeps a weekday schedule quiet over a weekend.
fn overdue(facts: &Facts, now: Timestamp) -> bool {
    if !facts.enabled {
        return false;
    }
    let (Ok(since), Ok(times)) = (
        facts.since.parse(),
        Schedule::parse(&facts.cron, &facts.timezone),
    ) else {
        return true;
    };
    times
        .next_after(since)
        .and_then(|first| times.next_after(first.at))
        .is_some_and(|second| second.at < now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Facts {
        Facts {
            keys: true,
            worker: true,
            kit_outdated: false,
            enabled: true,
            cron: "0 2 * * 1-5".to_owned(),
            timezone: "UTC".to_owned(),
            last_state: Some("complete".to_owned()),
            since: "2026-12-18T02:00:04.000000Z".to_owned(),
        }
    }

    #[test]
    fn each_thing_wrong_has_its_reason_and_a_fix() -> Result<(), Box<dyn std::error::Error>> {
        // Monday, after the first missed time; the good one is Friday's.
        let monday: Timestamp = "2026-12-21T09:00:00Z".parse()?;
        let wednesday: Timestamp = "2026-12-23T09:00:00Z".parse()?;
        let cases = [
            (good(), monday, HealthState::Ok, None),
            (
                good(),
                wednesday,
                HealthState::Attention,
                Some(PartReason::Overdue),
            ),
            (
                Facts {
                    enabled: false,
                    ..good()
                },
                wednesday,
                HealthState::Ok,
                None,
            ),
            (
                Facts {
                    last_state: None,
                    ..good()
                },
                wednesday,
                HealthState::Attention,
                Some(PartReason::Overdue),
            ),
            (
                Facts {
                    kit_outdated: true,
                    ..good()
                },
                monday,
                HealthState::Attention,
                Some(PartReason::KitOutdated),
            ),
            (
                Facts {
                    last_state: Some("failed".to_owned()),
                    kit_outdated: true,
                    ..good()
                },
                monday,
                HealthState::Attention,
                Some(PartReason::Failures),
            ),
            (
                Facts {
                    worker: false,
                    ..good()
                },
                monday,
                HealthState::Attention,
                Some(PartReason::NotRunning),
            ),
            (
                Facts {
                    keys: false,
                    worker: false,
                    ..good()
                },
                monday,
                HealthState::Unavailable,
                Some(PartReason::NotConfigured),
            ),
        ];
        for (facts, now, state, reason) in cases {
            let part = judge(&facts, now);
            assert_eq!((part.state, part.reason), (state, reason), "{facts:?}");
            assert_eq!(part.fix.is_some(), reason.is_some(), "{facts:?}");
        }
        Ok(())
    }
}
