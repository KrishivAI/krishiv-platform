// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which backups are deleted.

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_ext::storage::{BACKUPS_FOLDER, ObjectEntry};
use uuid::Uuid;

use crate::place::MANIFEST;

/// How long the files of a backup without a manifest stay: a look at what went wrong, and any clock difference.
const LEFTOVERS: SignedDuration = SignedDuration::from_hours(24);

/// Why a backup was made, as far as keeping goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// By the schedule or by hand: counted.
    Regular,
    /// Before an upgrade: kept until the next upgrade's, and not counted.
    Upgrade,
}

/// A complete backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kept {
    /// Its id.
    pub id: Uuid,
    /// Why it was made.
    pub why: Why,
    /// When it was complete.
    pub finished_at: Timestamp,
}

/// The backups to delete after a good one: all but the newest `keep` regular ones and the newest of an upgrade. At
/// least one regular backup always stays.
#[must_use]
pub fn expired(complete: &[Kept], keep: usize) -> Vec<Uuid> {
    let beyond = |why: Why, keep: usize| {
        let mut of: Vec<&Kept> = complete.iter().filter(|b| b.why == why).collect();
        of.sort_by_key(|b| std::cmp::Reverse((b.finished_at, b.id)));
        of.into_iter().skip(keep.max(1)).map(|b| b.id)
    };
    beyond(Why::Regular, keep)
        .chain(beyond(Why::Upgrade, 1))
        .collect()
}

/// The backups of `installation_id` among `files` that have no manifest and were started over a day before `now`.
/// `running` is never one of them. Names this crate does not write are left alone.
#[must_use]
pub fn abandoned(
    files: &[ObjectEntry],
    installation_id: Uuid,
    running: Option<Uuid>,
    now: Timestamp,
) -> Vec<Uuid> {
    let folder = format!("{BACKUPS_FOLDER}/{installation_id}/");
    let mut finished: BTreeMap<Uuid, bool> = BTreeMap::new();
    for file in files {
        let Some((id, name)) = file
            .key
            .strip_prefix(&folder)
            .and_then(|rest| rest.split_once('/'))
        else {
            continue;
        };
        // Only the spelling written here: `Uuid` reads others too.
        let Some(id) = Uuid::try_parse(id).ok().filter(|u| u.to_string() == id) else {
            continue;
        };
        *finished.entry(id).or_default() |= name == MANIFEST;
    }
    finished
        .into_iter()
        .filter(|(id, has_manifest)| !has_manifest && Some(*id) != running)
        .filter(|(id, _)| started_at(*id).is_some_and(|at| now.duration_since(at) > LEFTOVERS))
        .map(|(id, _)| id)
        .collect()
}

/// A backup's id is a version 7 UUID, made when it was asked for.
fn started_at(id: Uuid) -> Option<Timestamp> {
    let (seconds, nanos) = id.get_timestamp()?.to_unix();
    Timestamp::new(i64::try_from(seconds).ok()?, i32::try_from(nanos).ok()?).ok()
}
