// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! How much notebook content the relay holds at once, in all and for one person.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

const MIB: usize = 1024 * 1024;

/// The MiB of notebooks and outputs that are held at once. Parsed, they take a few times as much.
const ALL_MIB: usize = 512;

/// The part of them one person may have: the largest download with all its outputs, or two of the largest notebooks.
/// Further requests of the same person wait for their own earlier ones, so slow uploads of one person hold nobody else
/// up.
const PERSON_MIB: usize = 128;

/// The content held now.
pub(crate) struct Budget {
    all: Arc<Semaphore>,
    /// The people with a request that holds or waits. A semaphore lives as long as such a request does.
    people: Mutex<HashMap<Uuid, Weak<Semaphore>>>,
}

/// A part of the budget, given back when it is dropped.
pub(crate) struct Share {
    all: OwnedSemaphorePermit,
    person: OwnedSemaphorePermit,
}

impl Budget {
    pub(crate) fn new() -> Self {
        Self {
            all: Arc::new(Semaphore::new(ALL_MIB)),
            people: Mutex::default(),
        }
    }

    /// Waits until this person may hold `bytes` more. A request asks once, for all it may need: two waits could each
    /// hold what the other one needs.
    pub(crate) async fn reserve(&self, person: Uuid, bytes: usize) -> Result<Share, AcquireError> {
        let size = permits(bytes);
        // The person's own part first: who waits for it takes nothing of the rest.
        let person = self.of(person).acquire_many_owned(size).await?;
        let all = Arc::clone(&self.all).acquire_many_owned(size).await?;
        Ok(Share { all, person })
    }

    fn of(&self, person: Uuid) -> Arc<Semaphore> {
        let mut people = self.people.lock().unwrap_or_else(PoisonError::into_inner);
        people.retain(|_, part| part.strong_count() > 0);
        if let Some(part) = people.get(&person).and_then(Weak::upgrade) {
            return part;
        }
        let part = Arc::new(Semaphore::new(PERSON_MIB));
        people.insert(person, Arc::downgrade(&part));
        part
    }
}

impl Share {
    /// Gives back what is over `bytes`, once the size is known.
    pub(crate) fn shrink(&mut self, bytes: usize) {
        for part in [&mut self.all, &mut self.person] {
            let over = part
                .num_permits()
                .saturating_sub(usize::try_from(permits(bytes)).unwrap_or(usize::MAX));
            drop(part.split(over));
        }
    }
}

/// The permits for `bytes`: at least one, and never more than a person's part has.
fn permits(bytes: usize) -> u32 {
    u32::try_from(bytes.div_ceil(MIB).clamp(1, PERSON_MIB)).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "test code")]

    use std::time::Duration;

    use super::*;

    const A: Uuid = Uuid::from_u128(1);
    const B: Uuid = Uuid::from_u128(2);

    /// Whether the person gets `mib` without a wait for someone else.
    async fn now(budget: &Budget, person: Uuid, mib: usize) -> Option<Share> {
        tokio::time::timeout(Duration::from_millis(20), budget.reserve(person, mib * MIB))
            .await
            .ok()
            .map(Result::unwrap)
    }

    #[tokio::test]
    async fn one_person_waits_only_for_themselves() {
        let budget = Budget::new();
        let first = now(&budget, A, 64).await.unwrap();
        let _second = now(&budget, A, 64).await.unwrap();
        assert!(now(&budget, A, 1).await.is_none());
        assert_eq!(budget.all.available_permits(), ALL_MIB - 128);
        assert!(now(&budget, B, 128).await.is_some());
        drop(first);
        assert!(now(&budget, A, 64).await.is_some());
    }

    #[tokio::test]
    async fn everyone_together_stays_under_the_whole() {
        let budget = Budget::new();
        let mut held = Vec::new();
        for person in 10..14 {
            held.push(
                now(&budget, Uuid::from_u128(person), PERSON_MIB)
                    .await
                    .unwrap(),
            );
        }
        assert!(now(&budget, A, 1).await.is_none());
        held.pop();
        assert!(now(&budget, A, 1).await.is_some());
    }

    #[tokio::test]
    async fn a_share_shrinks_to_the_size_and_a_person_is_forgotten() {
        let budget = Budget::new();
        let mut share = now(&budget, A, 100).await.unwrap();
        share.shrink(3 * MIB + 1);
        assert_eq!(budget.all.available_permits(), ALL_MIB - 4);
        share.shrink(50 * MIB);
        assert_eq!(budget.all.available_permits(), ALL_MIB - 4);
        assert!(now(&budget, A, 124).await.is_some());
        drop(share);
        assert_eq!(budget.all.available_permits(), ALL_MIB);
        drop(now(&budget, B, 1).await);
        assert!(!budget.people.lock().unwrap().contains_key(&A));
    }
}
