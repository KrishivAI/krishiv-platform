// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd purge held` and `platformd purge release <time>`: what the trash purge's safety stop holds, and its
//! release by who runs the install (`storage.md` section 5.5).
//!
//! `held` prints the time to give to `release`, so a release allows what its operator was shown and no more. It writes
//! a `purge.release` record of the install before it takes effect: one that failed half-way is recorded and allowed
//! nothing.

use jiff::Timestamp;
use krishiv_platform_catalog::trash::{Stopped, due_at, release, stopped};
use krishiv_platform_store::Store;
use krishiv_platform_store::records::audit::{
    AuditRecord, Object as AuditObject, Outcome as RecordOutcome, RecordTable,
};
use uuid::Uuid;

/// What a wrong command line is answered.
pub const USAGE: &str =
    "usage: platformd purge held | platformd purge release <time that `purge held` printed>";

/// The line when the safety stop holds nothing.
pub const NOTHING: &str = "the safety stop holds no dropped table or volume";

/// What `purge` was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// Say what is held.
    Held,
    /// Allow the purge of what was held at this time.
    Release(Timestamp),
}

/// Why a release allowed nothing.
#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    /// The time is later than what the purge has reached, so nobody was shown what it would allow.
    #[error(
        "{0} is later than what the purge has reached; use the time that `platformd purge held` prints"
    )]
    TooLate(Timestamp),
    /// Nothing is held at the time.
    #[error("{NOTHING} at {0}")]
    NothingHeld(Timestamp),
    /// The store refused.
    #[error(transparent)]
    Store(#[from] krishiv_platform_store::StoreError),
}

/// Reads the words after `purge`.
///
/// # Errors
/// What is wrong with them, for a person.
pub fn parse_args(words: &[String]) -> Result<Asked, String> {
    match words {
        [held] if held == "held" => Ok(Asked::Held),
        [release, at] if release == "release" => at
            .parse()
            .map(Asked::Release)
            .map_err(|_| format!("`{}` is not a time; {USAGE}", at.escape_debug())),
        _ => Err(USAGE.to_owned()),
    }
}

/// Runs `asked` and answers what to print.
///
/// # Errors
/// [`ReleaseError`]; nothing is allowed then.
pub async fn run(store: &Store, asked: Asked) -> Result<String, ReleaseError> {
    // The database's clock: this command may run on another machine than the purge.
    let due = due_at(store.database_now().await?)?;
    match asked {
        Asked::Held => Ok(held_text(held(store, due).await?, due)),
        Asked::Release(through) => {
            if through > due {
                return Err(ReleaseError::TooLate(through));
            }
            let stop = held(store, through)
                .await?
                .ok_or(ReleaseError::NothingHeld(through))?;
            record(store, stop, through).await?;
            let mut tx = store.cross_organization().await?;
            release(&mut tx, through).await?;
            tx.commit().await?;
            Ok(format!(
                "released {} dropped tables and volumes, {} bytes: the next runs of the purge delete them and their \
                 files\n",
                stop.objects, stop.bytes
            ))
        }
    }
}

async fn held(store: &Store, due: Timestamp) -> Result<Option<Stopped>, ReleaseError> {
    let mut tx = store.cross_organization().await?;
    let stop = stopped(&mut tx, due).await?;
    tx.commit().await?;
    Ok(stop)
}

/// The text of `purge held`.
fn held_text(stop: Option<Stopped>, due: Timestamp) -> String {
    stop.map_or_else(
        || format!("{NOTHING}\n"),
        |stop| {
            format!(
                "the safety stop holds {} dropped tables and volumes, {} bytes, whose time in the trash ended by \
                 {due}\nTo delete them and their files for good: platformd purge release {due}\n",
                stop.objects, stop.bytes
            )
        },
    )
}

/// The install's `purge.release` record.
async fn record(store: &Store, stop: Stopped, through: Timestamp) -> Result<(), ReleaseError> {
    let (objects, bytes, through) = (
        stop.objects.to_string(),
        stop.bytes.to_string(),
        through.to_string(),
    );
    let details = [
        ("objects", objects.as_str()),
        ("bytes", bytes.as_str()),
        ("through", through.as_str()),
    ];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        "purge.release",
        RecordOutcome::Allowed,
    );
    record.object = Some(AuditObject {
        kind: "trash",
        id: None,
        name: None,
    });
    record.details = &details;
    Ok(store.record_install_event(&record).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn a_release_names_the_time_it_was_shown() -> Result<(), Box<dyn std::error::Error>> {
        let at: Timestamp = "2026-12-22T10:00:00.000001Z".parse()?;
        assert_eq!(parse_args(&words("held")), Ok(Asked::Held));
        assert_eq!(
            parse_args(&words(&format!("release {at}"))),
            Ok(Asked::Release(at))
        );
        for wrong in ["", "release", "release all", "held now", "release 1 2"] {
            assert!(parse_args(&words(wrong)).is_err(), "{wrong}");
        }
        let stop = Stopped {
            objects: 51,
            bytes: 7,
        };
        let text = held_text(Some(stop), at);
        assert!(
            text.contains(&format!("platformd purge release {at}\n")),
            "{text}"
        );
        assert_eq!(held_text(None, at), format!("{NOTHING}\n"));
        Ok(())
    }
}
