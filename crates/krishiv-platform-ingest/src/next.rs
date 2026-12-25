// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which load of a stream comes next.
//!
//! [`next`] walks the parents of the table's current snapshot to the newest commit of the stream. That load's end is the
//! position. It answers with one [`Step`]; the caller writes the row of an issued load, runs the load with its write
//! key and, once it is committed, asks again until there is nothing to load.
//!
//! The engine takes a write key that any snapshot in the metadata has as success, without a write. So a load is
//! repeated under its number only while it is the same load, and a rolled back number does not return.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use uuid::Uuid;

use crate::definition::Mode;
use crate::load::{Load, Position, Range, Settings, SourceKey};

/// One snapshot in the table's metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Its id.
    pub id: i64,
    /// Its parent's id; none for the table's first snapshot. The parent may have expired from the metadata.
    pub parent: Option<i64>,
    /// The write key of its commit.
    pub write_key: Option<String>,
}

/// The table's metadata, read once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    /// The current snapshot of `main`.
    pub current: Option<i64>,
    /// Every snapshot in the metadata, in any order.
    pub snapshots: Vec<Snapshot>,
}

/// What the user has to decide for a stream that cannot go on by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// The number of the load that the answer allows.
    pub number: u64,
    /// The number of the stream's newest load in the table's history, if there is one.
    pub newest: Option<u64>,
    /// The settings in the definition, which the load would have.
    pub settings: Settings,
    /// Why the stream cannot go on.
    pub why: Why,
}

/// Why a stream cannot go on by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// The table's rows were loaded with another mode or cursor. The user has to agree to a load that replaces them, or
    /// to give a start value.
    SettingsChanged {
        /// The settings of the newest load in the table.
        loaded: Settings,
    },
    /// Snapshots that could hold the stream's last load have expired, so a load could add rows twice.
    HistoryCut,
    /// The table has this load of the stream, and the platform has no row of it, or one without an end.
    UnknownLoad(u64),
    /// The cursor column has another type than at the last load.
    CursorType,
}

/// The user's answer to one question. It is good for one issued load, and only while [`next`] would ask exactly that
/// question: an answer that was not used in time never agrees to a later replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The question as the user saw it.
    pub question: Question,
    /// What the user chose.
    pub choice: Choice,
}

/// What the user can choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Read everything again and replace the table's rows.
    Replace,
    /// Keep the rows and load those above this value of the cursor. Does not fit `full`.
    StartAfter(Position),
}

/// What [`next`] decides from.
#[derive(Debug, Clone, Copy)]
pub struct Stream<'a> {
    /// The stream's source.
    pub source: &'a SourceKey,
    /// The settings in the definition.
    pub settings: &'a Settings,
    /// The run that asks.
    pub run: Uuid,
    /// Every issued load of the stream, in any order.
    pub issued: &'a [Load],
    /// The highest cursor value in the source now; none if it has no rows. `full` does not use it.
    pub highest: Option<Position>,
    /// The user's answer, if no load has used it yet.
    pub answer: Option<&'a Answer>,
}

/// What a stream does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Run this issued load, again or for the first time: it is not in the table.
    Resume(Load),
    /// Issue a load with a new number.
    ///
    /// Two runs that ask at once get the same number, so the store has to hold a stream's number only once. The run
    /// whose row is refused asks again.
    Issue {
        /// The number, above every number the stream has had.
        number: u64,
        /// What it covers.
        range: Range,
        /// Whether it uses the user's answer up.
        answered: bool,
    },
    /// The run's load is in the table, or the source has nothing new.
    Nothing,
    /// The stream stops until the user has answered.
    Ask(Question),
    /// The highest number is used. No answer helps.
    NoNumberLeft,
}

/// What the walk through the current snapshot's parents found.
#[derive(Debug, Default)]
struct Walk {
    /// The number of the stream's newest load in it.
    newest: Option<u64>,
    /// Whether it came to the base of the last issued load before any load of the stream.
    reached_base: bool,
    /// Whether it saw the table's first snapshot, so that nothing is hidden.
    complete: bool,
}

/// The number of the stream's load that made a snapshot.
fn number(snapshot: &Snapshot, prefix: &str) -> Option<u64> {
    snapshot
        .write_key
        .as_ref()?
        .strip_prefix(prefix)?
        .parse()
        .ok()
}

fn walk(table: &Table, prefix: &str, base: Option<i64>) -> Walk {
    let by_id: BTreeMap<i64, &Snapshot> = table.snapshots.iter().map(|s| (s.id, s)).collect();
    let mut found = Walk::default();
    let mut at = table.current;
    // A chain is never longer than the list, so damaged metadata with a circle ends too.
    for _ in 0..=table.snapshots.len() {
        let Some(id) = at else {
            found.complete = true;
            found.reached_base |= base.is_none();
            break;
        };
        let Some(snapshot) = by_id.get(&id) else {
            break;
        };
        found.reached_base |= base == Some(id);
        found.newest = number(snapshot, prefix);
        if found.newest.is_some() {
            break;
        }
        at = snapshot.parent;
    }
    found
}

/// Which load of a stream comes next.
#[must_use]
pub fn next(table: &Table, stream: &Stream<'_>) -> Step {
    let prefix = stream.source.prefix();
    let last = stream.issued.iter().max_by_key(|load| load.number);
    let walk = walk(table, &prefix, last.and_then(|load| load.base));
    let newest = walk
        .newest
        .map(|n| (n, stream.issued.iter().find(|load| load.number == n)));

    if let Some(last) = last {
        if walk.newest == Some(last.number) {
            if last.run == stream.run {
                return Step::Nothing;
            }
        } else if last.settings == *stream.settings
            && !table
                .snapshots
                .iter()
                .any(|s| number(s, &prefix) == Some(last.number))
        {
            // Nothing of the stream was committed or rolled back since the load was issued, so it is still the next one.
            let same_start = newest.and_then(|(_, load)| load).is_some_and(|load| {
                // A full load does not depend on what is in the table.
                load.settings == last.settings
                    && (last.settings.mode == Mode::Full
                        || (last.range.from.is_some() && load.range.to == last.range.from))
            });
            if walk.reached_base || same_start {
                return Step::Resume(last.clone());
            }
        }
    }

    // A number in the metadata without a row is used too.
    let used = table
        .snapshots
        .iter()
        .filter_map(|s| number(s, &prefix))
        .chain(last.map(|load| load.number))
        .max()
        .unwrap_or(0);
    let Some(free) = used.checked_add(1) else {
        return Step::NoNumberLeft;
    };

    let full = stream.settings.mode == Mode::Full;
    let why = match newest {
        Some((_, Some(load))) if load.settings != *stream.settings => Why::SettingsChanged {
            loaded: load.settings.clone(),
        },
        // Only a full load has no end.
        Some((n, Some(load))) if load.range.to.is_none() && !full => Why::UnknownLoad(n),
        Some((_, Some(load))) => match stream.issue(free, load.range.to, full, false) {
            Some(step) => return step,
            None => Why::CursorType,
        },
        Some((n, None)) => Why::UnknownLoad(n),
        None => {
            // The base of a stream's first load has no load of the stream before it, whatever has expired there. The
            // base of a later one does not say that: the earlier loads may be among the expired snapshots.
            let is_new = last.is_none_or(|load| {
                walk.complete
                    || (walk.reached_base && load.range.from.is_none() && !load.range.replace)
            });
            if is_new && let Some(step) = stream.issue(free, None, full, false) {
                return step;
            }
            Why::HistoryCut
        }
    };
    stream.ask(free, walk.newest, why)
}

impl Stream<'_> {
    /// The load that the user's answer to this question allows; the question if there is no such answer, or one that
    /// does not fit the mode or the cursor's type.
    fn ask(&self, number: u64, newest: Option<u64>, why: Why) -> Step {
        let question = Question {
            number,
            newest,
            settings: self.settings.clone(),
            why,
        };
        self.answer
            .filter(|answer| answer.question == question)
            .and_then(|answer| match (answer.choice, self.settings.mode) {
                (Choice::Replace, _) => self.issue(number, None, true, true),
                (Choice::StartAfter(_), Mode::Full) => None,
                (Choice::StartAfter(from), _) => self.issue(number, Some(from), false, true),
            })
            .unwrap_or(Step::Ask(question))
    }

    /// The load above `from`, or [`Step::Nothing`] if the source has no rows there. None if `from` and the source's
    /// highest value are of different types.
    fn issue(
        &self,
        number: u64,
        from: Option<Position>,
        replace: bool,
        answered: bool,
    ) -> Option<Step> {
        let to = if self.settings.mode == Mode::Full {
            None
        } else {
            let Some(highest) = self.highest else {
                return Some(Step::Nothing);
            };
            // A lower value than before is nothing new too: rows were removed from the source.
            if let Some(from) = from
                && highest.partial_cmp(&from)? != Ordering::Greater
            {
                return Some(Step::Nothing);
            }
            Some(highest)
        };
        Some(Step::Issue {
            number,
            range: Range { from, to, replace },
            answered,
        })
    }
}

#[cfg(test)]
#[path = "next_tests.rs"]
mod tests;
