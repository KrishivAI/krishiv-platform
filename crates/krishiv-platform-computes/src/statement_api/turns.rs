// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! One task at a time takes a statement from its row to its submit.
//!
//! A repeat of an `Idempotency-Key` has a task of its own, in case the first one is gone, and its request may rest on
//! another token or session than the first. The task that holds the row's [`Turn`] decides whether the row goes on, and
//! holds it until the row says what came of its submit; the others wait for it, follow a statement
//! that is on its way, and then find what it left. The first
//! request takes the turn before its row can be seen, so no repeat is ever before it. The turns are this process's, and
//! one process serves an installation: a row whose process ended is taken on by its next repeat.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use uuid::Uuid;

/// The turns of the rows that a task holds or waits for; the others leave the map at the next use.
#[derive(Default)]
pub(super) struct Turns(Mutex<HashMap<Uuid, Weak<AsyncMutex<()>>>>);

/// The right to take one row on; dropping it gives it to the next task.
pub(super) struct Turn(#[expect(dead_code, reason = "held for its drop")] OwnedMutexGuard<()>);

impl Turns {
    fn of(&self, id: Uuid) -> Arc<AsyncMutex<()>> {
        let mut turns = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        turns.retain(|_, turn| turn.strong_count() > 0);
        if let Some(turn) = turns.get(&id).and_then(Weak::upgrade) {
            return turn;
        }
        let turn = Arc::default();
        turns.insert(id, Arc::downgrade(&turn));
        turn
    }

    /// The turn of a row that is not written yet; `None` when a task has it already.
    pub(super) fn first(&self, id: Uuid) -> Option<Turn> {
        self.of(id).try_lock_owned().ok().map(Turn)
    }

    /// The turn of the row `id`, once the tasks before have given it up.
    pub(super) async fn wait(&self, id: Uuid) -> Turn {
        Turn(self.of(id).lock_owned().await)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn a_row_has_one_turn_at_a_time_and_leaves_nothing_behind() {
        let turns = Turns::default();
        let (id, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let first = turns.first(id);
        assert!(first.is_some());
        assert!(turns.first(id).is_none());
        let short = Duration::from_millis(20);
        assert!(tokio::time::timeout(short, turns.wait(id)).await.is_err());
        drop(turns.wait(other).await);
        drop(first);
        drop(turns.wait(id).await);
        let _last = turns.wait(other).await;
        let left = turns.0.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(left.len(), 1);
    }
}
