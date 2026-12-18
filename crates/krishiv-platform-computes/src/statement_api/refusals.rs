// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The messages of statements the engine refused at their submit (a syntax error, an unknown table).
//!
//! The engine keeps nothing of such a statement, the row never has the message, and the console's run does not
//! wait for the submit (`wait_timeout: 0`): so this process remembers it in memory for [`LIFE`], for the state
//! route to answer. Never written anywhere. Another replica, or this one after a restart, answers the fixed text.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::engine::EngineFailure;

/// How long a message is remembered.
const LIFE: Duration = Duration::from_secs(10 * 60);

/// The most bytes of messages remembered; past it the oldest go first. A message larger than this alone is not
/// remembered, and the others stay.
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// What an entry counts besides its texts, so short messages are bounded too.
const ENTRY_BYTES: usize = 128;

struct Entry {
    statement: Uuid,
    class: String,
    message: String,
    at: Instant,
}

impl Entry {
    fn bytes(&self) -> usize {
        ENTRY_BYTES + self.class.len() + self.message.len()
    }
}

/// The remembered messages, oldest first.
#[derive(Default)]
pub(super) struct Refusals(Mutex<VecDeque<Entry>>);

impl Refusals {
    /// Remembers the message of `failure` for `statement`.
    pub(super) fn remember(&self, statement: Uuid, failure: &EngineFailure) {
        self.insert(statement, failure, Instant::now(), MAX_BYTES);
    }

    /// The message of `statement`'s refusal with the row's `class`, while it is remembered. The caller has checked
    /// that the row is its reader's.
    pub(super) fn message(&self, statement: Uuid, class: &str) -> Option<String> {
        self.get(statement, class, Instant::now())
    }

    fn insert(&self, statement: Uuid, failure: &EngineFailure, now: Instant, max_bytes: usize) {
        let mut entries = self.entries(now);
        entries.retain(|e| e.statement != statement);
        if ENTRY_BYTES + failure.class.len() + failure.message.len() > max_bytes {
            return;
        }
        entries.push_back(Entry {
            statement,
            class: failure.class.clone(),
            message: failure.message.clone(),
            at: now,
        });
        let mut bytes: usize = entries.iter().map(Entry::bytes).sum();
        while bytes > max_bytes {
            let Some(oldest) = entries.pop_front() else {
                break;
            };
            bytes -= oldest.bytes();
        }
    }

    fn get(&self, statement: Uuid, class: &str, now: Instant) -> Option<String> {
        self.entries(now)
            .iter()
            .find(|e| e.statement == statement && e.class == class)
            .map(|e| e.message.clone())
    }

    /// The entries, without those past their life.
    fn entries(&self, now: Instant) -> MutexGuard<'_, VecDeque<Entry>> {
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        while entries
            .front()
            .is_some_and(|e| now.saturating_duration_since(e.at) >= LIFE)
        {
            entries.pop_front();
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure(message: &str) -> EngineFailure {
        EngineFailure {
            class: "PARSE_SYNTAX_ERROR".to_owned(),
            sqlstate: None,
            start: None,
            stop: None,
            message: message.to_owned(),
        }
    }

    #[test]
    fn a_message_is_answered_again_until_its_life_ends() {
        let refusals = Refusals::default();
        let (id, now) = (Uuid::from_u128(1), Instant::now());
        refusals.insert(id, &failure("at 'x'"), now, MAX_BYTES);
        let just_before = now + LIFE - Duration::from_secs(1);
        for at in [now, just_before] {
            assert_eq!(
                refusals.get(id, "PARSE_SYNTAX_ERROR", at).as_deref(),
                Some("at 'x'")
            );
        }
        assert_eq!(refusals.get(id, "OTHER", now), None, "another end");
        assert_eq!(
            refusals.get(Uuid::from_u128(2), "PARSE_SYNTAX_ERROR", now),
            None
        );
        assert_eq!(refusals.get(id, "PARSE_SYNTAX_ERROR", now + LIFE), None);
        assert!(refusals.entries(now).is_empty(), "forgotten, not hidden");
    }

    #[test]
    fn the_oldest_go_past_the_bound_and_a_repeat_replaces() {
        let refusals = Refusals::default();
        let now = Instant::now();
        let text = "m".repeat(100);
        let one = ENTRY_BYTES + "PARSE_SYNTAX_ERROR".len() + text.len();
        for n in [1, 2, 2, 3] {
            refusals.insert(Uuid::from_u128(n), &failure(&text), now, 2 * one);
        }
        let held = || -> Vec<u128> {
            let entries = refusals.entries(now);
            entries.iter().map(|e| e.statement.as_u128()).collect()
        };
        assert_eq!(held(), [2, 3]);
        // One alone over the bound is not held, and the others stay.
        refusals.insert(
            Uuid::from_u128(4),
            &failure(&"m".repeat(3 * one)),
            now,
            2 * one,
        );
        assert_eq!(held(), [2, 3]);
    }
}
