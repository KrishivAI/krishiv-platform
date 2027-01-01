// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which backups are deleted.

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_ext::storage::{BACKUPS_FOLDER, ObjectEntry};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::place::{MANIFEST, Place};

/// How long the files of a backup without a manifest stay: a look at what went wrong, and any clock difference.
const LEFTOVERS: SignedDuration = SignedDuration::from_hours(24);

/// How long a lowered number of backups waits: time to see that it was lowered, and to raise it again.
const LOWERED: SignedDuration = SignedDuration::from_hours(7 * 24);

/// The age before which no regular backup is deleted, however many there are. The schedule's times and the requests can
/// be written by whoever breaks into the API, so backup after backup could otherwise push the good ones out within
/// hours.
pub const YOUNG: SignedDuration = SignedDuration::from_hours(7 * 24);

/// Why a backup was made, as far as keeping goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

/// The backups to delete after a good one: the regular ones that are `min_age` old at `now` ([`YOUNG`]) and not among
/// the newest `keep`, and all but the newest of an upgrade. At least one regular backup always stays.
#[must_use]
pub fn expired(
    complete: &[Kept],
    keep: usize,
    min_age: SignedDuration,
    now: Timestamp,
) -> Vec<Uuid> {
    let beyond = |why: Why, keep: usize| {
        let mut of: Vec<&Kept> = complete.iter().filter(|b| b.why == why).collect();
        of.sort_by_key(|b| std::cmp::Reverse((b.finished_at, b.id)));
        of.into_iter().skip(keep.max(1))
    };
    beyond(Why::Regular, keep)
        .filter(|b| now.duration_since(b.finished_at) >= min_age)
        .chain(beyond(Why::Upgrade, 1))
        .map(|b| b.id)
        .collect()
}

/// How many backups are kept, as the worker saw it over time. The schedule's own number can be changed by whoever
/// breaks into the API, so a lower one deletes nothing until it has stood for seven days. The worker keeps this where
/// the API cannot write.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeepRecord {
    /// The number backups are deleted by; `None` deletes nothing.
    in_force: Option<u32>,
    /// A lower one that waits.
    next: Option<Lowered>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Lowered {
    keep: u32,
    since: Timestamp,
}

impl KeepRecord {
    /// The number backups are deleted by now; `None` deletes nothing.
    #[must_use]
    pub fn in_force(&self) -> Option<u32> {
        self.in_force
    }

    /// The record after the schedule was seen to say `keep` at `now`. A higher number counts at once. A lower one
    /// counts after seven days in which the schedule never said more than the number in force before it and never
    /// less than `keep`. A record that is new, or was lost, has no number in force and waits too.
    #[must_use]
    pub fn seen(&self, keep: u32, now: Timestamp) -> Self {
        if self.in_force.is_some_and(|in_force| keep >= in_force) {
            return Self {
                in_force: Some(keep),
                next: None,
            };
        }
        let since = match &self.next {
            // A time to come is of a clock that was wrong.
            Some(next) if keep >= next.keep => next.since.min(now),
            _ => now,
        };
        if now.duration_since(since) >= LOWERED {
            return Self {
                in_force: Some(keep),
                next: None,
            };
        }
        Self {
            in_force: self.in_force,
            next: Some(Lowered { keep, since }),
        }
    }
}

/// The backups of `installation_id` among `files` that have no manifest and were started over a day before `now`.
/// `running` is never one of them. A folder that holds a name this crate does not write is left alone: the whole
/// folder would be deleted.
#[must_use]
pub fn abandoned(
    files: &[ObjectEntry],
    installation_id: Uuid,
    running: Option<Uuid>,
    now: Timestamp,
) -> Vec<Uuid> {
    let folder = format!("{BACKUPS_FOLDER}/{installation_id}/");
    let mut kept: BTreeMap<Uuid, bool> = BTreeMap::new();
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
        *kept.entry(id).or_default() |= name == MANIFEST || !Place::writes(name);
    }
    kept.into_iter()
        .filter(|(id, kept)| !kept && Some(*id) != running)
        .filter(|(id, _)| started_at(*id).is_some_and(|at| now.duration_since(at) > LEFTOVERS))
        .map(|(id, _)| id)
        .collect()
}

/// A backup's id is a version 7 UUID, made when it was asked for.
fn started_at(id: Uuid) -> Option<Timestamp> {
    let (seconds, nanos) = id.get_timestamp()?.to_unix();
    Timestamp::new(i64::try_from(seconds).ok()?, i32::try_from(nanos).ok()?).ok()
}
