// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The replica's decision cache (queue row ID1-6 part 2).
//!
//! **Rule 8:** a replica caches decisions for at most [`TTL`] (5 seconds) and drops an entry on the outbox event
//! of the grant or the membership, and every entry of a principal on its `principal.state_changed` (rule 4); a
//! decision for a `MANAGE`-level action is never served from the cache. So [`Cache::get`] answers nothing for
//! [`Verb::Manage`] and [`Cache::put`] keeps nothing for it.
//!
//! **What an event drops** ([`Cache::on_event`], *mine; the drop is a superset, never finer than the event can
//! name): `grant.changed`, `grant.revoked`, `membership.ended`, `role.changed`, `policy.created`,
//! `policy.deleted`, `policy.block_released`, `tag.assignment_changed` and `tag.deleted` (a grant on a tag reads what carries it) drop every
//! entry of the event's workspace, or of the organization when the event names none; `team.member_removed` drops the
//! organization's (a team holds grants in any workspace); `principal.state_changed` drops every entry of its subject, the principal,
//! in every workspace. Any other kind drops nothing. A reader told to reload (the outbox's `Read::Reload`: it may
//! have missed events) calls [`Cache::clear`]. An event that adds a right (`grant.changed` included) also drops,
//! so a new grant is seen at once on a replica that got the event and within [`TTL`] on one that did not.
//!
//! **Never past a grant's end** (`grants.expires_at`): no version rises and no event comes at the moment a grant
//! ends, so an entry lives for the shorter of the time to live and [`Read::holds_for`](read::Read::holds_for), the
//! time to the first end among the rows its decision was read with, both counted from before the read was sent.
//!
//! **Never older than the versions** (section 8's first-step row): each entry keeps the [`Stamp`] its decision was
//! read under, and [`Cache::decide_many`] reads the stamp now (one short statement, [`read::stamp`]) before it
//! serves anything: an entry whose stamp differs is not served, so a replica that missed an event, or kept a
//! decision read before a commit it handled the event of, does not serve it once the change committed. Every right
//! in a workspace raises its permission version; the principal's organization roles raise its `event_seq`; every
//! writer of the principal's `state` raises its `principals.version` (a write of a column no decision reads, such
//! as `last_sign_in_at`, need not). The coming `principal.state_changed` writer also raises every workspace's
//! permission version (rule 4). A team member's removal is in none of them (the team's rows are gone, not
//! versioned): it drops by its event and else ends by [`TTL`].
//!
//! **Bounded**: the caller chooses the key (a made-up object id gets its own entry, which parity with a hidden one
//! needs), so the map holds at most [`CAPACITY`] entries: a [`Cache::put`] into a full map keeps nothing (the
//! decision is still answered, only not kept), on the stand-in and the real path alike. Expired entries are swept
//! by a `put` at most once per [`SWEEP`], so a put costs O(1) between sweeps. A key whose node ids add up to more
//! than [`KEY_BYTES`] is never kept, so a replica's map is bounded in bytes too (about [`CAPACITY`] times
//! [`KEY_BYTES`] plus the fixed part, some 100 MB at worst). The accepted cost: one caller that keeps [`CAPACITY`]
//! fresh keys alive (some 10,000 new ids a second) stops every other caller's decisions from being kept on that
//! replica until its entries expire; every answer stays correct and only costs the read.
//!
//! Entries are keyed by organization, workspace, principal, verb and the whole path as the caller gave it (owners
//! included), so a changed owner is a different key, never a stale hit.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use krishiv_platform_store::outbox::Event;
use krishiv_platform_store::{Store, StoreError};
use uuid::Uuid;

use crate::decision::{Decision, Node, Verb};
use crate::read::{self, Stamp};

/// The longest a cached decision is served (rule 8).
pub const TTL: Duration = Duration::from_secs(5);

/// The most entries a cache keeps.
pub const CAPACITY: usize = 50_000;

/// The most bytes of node ids a kept key holds (the sum over its path). A longer key is decided and answered, never
/// kept: the frame does not bound a path parameter's length, so without this the worst case is [`CAPACITY`] times
/// the longest URI the listener takes. A real object can pass it (`grants.object_id` takes up to 1,100 bytes a
/// node, so two long ids under the workspace do): it is then never kept, and every decision on it costs the read.
/// Correct, and rare.
pub const KEY_BYTES: usize = 2_048;

/// The shortest time between two sweeps of expired entries.
pub const SWEEP: Duration = Duration::from_secs(1);

/// What a decision is cached under.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    /// The organization.
    pub org: Uuid,
    /// The workspace the path is rooted at.
    pub workspace: Uuid,
    /// The principal the decision is for.
    pub principal: Uuid,
    /// The verb asked.
    pub verb: Verb,
    /// The object's path from the workspace down, as the caller resolved it.
    pub path: Vec<Node>,
}

/// A replica's decision cache: at most [`TTL`] per entry, dropped by the outbox events of rule 8.
#[derive(Debug)]
pub struct Cache {
    ttl: Duration,
    capacity: usize,
    entries: Mutex<Entries>,
}

/// A kept decision.
#[derive(Debug)]
struct Entry {
    /// When its read was asked for.
    at: Instant,
    /// How long after `at` it is served.
    lives: Duration,
    stamp: Stamp,
    decision: Decision,
}

impl Entry {
    fn is_live(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) < self.lives
    }
}

/// The map and when it was last swept.
#[derive(Debug, Default)]
struct Entries {
    map: HashMap<Key, Entry>,
    swept: Option<Instant>,
}

impl Default for Cache {
    fn default() -> Self {
        Self::new(TTL)
    }
}

impl Cache {
    /// A cache that serves an entry for `ttl`, capped at [`TTL`], and keeps at most [`CAPACITY`] entries.
    #[must_use]
    pub fn new(ttl: Duration) -> Self {
        Self::with_capacity(ttl, CAPACITY)
    }

    /// As [`Cache::new`], keeping at most `capacity` entries (never more than [`CAPACITY`]).
    #[must_use]
    pub fn with_capacity(ttl: Duration, capacity: usize) -> Self {
        Self {
            ttl: ttl.min(TTL),
            capacity: capacity.min(CAPACITY),
            entries: Mutex::new(Entries::default()),
        }
    }

    fn entries(&self) -> MutexGuard<'_, Entries> {
        // A panic while the lock was held left at worst a missing or a whole entry: every write is one insert or
        // one retain, so the map is never half-changed and is safe to keep using.
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The cached decision for `key` at `now`, if one read under `stamp` and still in its time is
    /// kept; never for `MANAGE`. An entry of another stamp or past its time is removed.
    #[must_use]
    pub fn get(&self, key: &Key, stamp: Stamp, now: Instant) -> Option<Decision> {
        if key.verb == Verb::Manage {
            return None;
        }
        let entries = &mut self.entries().map;
        match entries.get(key) {
            Some(entry) if entry.stamp == stamp && entry.is_live(now) => {
                Some(entry.decision.clone())
            }
            Some(_) => {
                entries.remove(key);
                None
            }
            None => None,
        }
    }

    /// Keeps `decision` for `key`, read at `at` under `stamp`, for the time to live or for `holds_for` (the read's,
    /// [`read::Read::holds_for`]) when that is shorter; a `MANAGE` decision is not kept, and nothing new is
    /// kept while the cache holds its capacity. Expired entries are swept first when the last sweep is [`SWEEP`]
    /// old or more.
    pub fn put(
        &self,
        key: Key,
        stamp: Stamp,
        decision: Decision,
        at: Instant,
        holds_for: Option<Duration>,
    ) {
        if key.verb == Verb::Manage
            || key.path.iter().map(|n| n.id.len()).sum::<usize>() > KEY_BYTES
        {
            return;
        }
        let mut entries = self.entries();
        let lives = holds_for.map_or(self.ttl, |holds| holds.min(self.ttl));
        if entries
            .swept
            .is_none_or(|swept| at.saturating_duration_since(swept) >= SWEEP)
        {
            entries.map.retain(|_, entry| entry.is_live(at));
            entries.swept = Some(at);
        }
        if entries.map.len() >= self.capacity && !entries.map.contains_key(&key) {
            return;
        }
        entries.map.insert(
            key,
            Entry {
                at,
                lives,
                stamp,
                decision,
            },
        );
    }

    /// Drops what the outbox event `event` may have changed (the module doc's table).
    pub fn on_event(&self, event: &Event) {
        let org = event.org_id;
        match event.kind.as_str() {
            "grant.changed"
            | "grant.revoked"
            | "membership.ended"
            | "role.changed"
            | "policy.created"
            | "policy.deleted"
            | "policy.block_released"
            | "tag.assignment_changed"
            | "tag.deleted" => match event.workspace_id {
                Some(workspace) => {
                    self.drop_where(|key| key.org == org && key.workspace == workspace)
                }
                None => self.drop_where(|key| key.org == org),
            },
            "team.member_removed" => self.drop_where(|key| key.org == org),
            "principal.state_changed" => {
                let principal = event.subject_id;
                self.drop_where(|key| key.org == org && key.principal == principal);
            }
            _ => {}
        }
    }

    /// Drops every entry: the outbox reader was told to reload and may have missed events.
    pub fn clear(&self) {
        self.entries().map.clear();
    }

    /// How many entries are kept, expired ones included until the next sweep.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries().map.len()
    }

    /// Whether no entry is kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn drop_where(&self, gone: impl Fn(&Key) -> bool) {
        self.entries().map.retain(|key, _| !gone(key));
    }

    /// [`read::decide_many`] through the cache: the stamp is read first ([`read::stamp`]); the paths with a kept
    /// decision of that stamp are answered from it, the others in one store read, and their decisions kept under
    /// the stamp that read saw. The answer is in the order of `paths`.
    ///
    /// # Errors
    ///
    /// The store reads' ([`read::stamp`], [`read::read`]).
    pub async fn decide_many(
        &self,
        store: &Store,
        org: Uuid,
        workspace: Uuid,
        principal: Uuid,
        verb: Verb,
        paths: &[&[Node]],
    ) -> Result<Vec<Decision>, StoreError> {
        let key = |path: &[Node]| Key {
            org,
            workspace,
            principal,
            verb,
            path: path.to_vec(),
        };
        let asked = Instant::now();
        let stamp = if verb == Verb::Manage {
            None
        } else {
            Some(read::stamp(store, org, workspace, principal).await?)
        };
        let mut answers: Vec<Option<Decision>> = paths
            .iter()
            .map(|path| stamp.and_then(|stamp| self.get(&key(path), stamp, asked)))
            .collect();
        let missing: Vec<&[Node]> = paths
            .iter()
            .zip(&answers)
            .filter(|(_, answer)| answer.is_none())
            .map(|(path, _)| *path)
            .collect();
        if !missing.is_empty() {
            let read = read::read(store, org, workspace, principal, &missing).await?;
            for (path, answer) in paths.iter().zip(answers.iter_mut()) {
                if answer.is_none() {
                    let decision = read.decide(workspace, path, verb);
                    self.put(
                        key(path),
                        read.stamp,
                        decision.clone(),
                        asked,
                        read.holds_for,
                    );
                    *answer = Some(decision);
                }
            }
        }
        Ok(answers.into_iter().flatten().collect())
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use super::*;
    use crate::decision::{Kind, Outcome};

    const S: Stamp = Stamp {
        permissions: 3,
        principal: 7,
        principal_version: 2,
    };

    fn key(org: Uuid, workspace: Uuid, principal: Uuid, verb: Verb) -> Key {
        Key {
            org,
            workspace,
            principal,
            verb,
            path: vec![Node {
                kind: Kind::Workspace,
                id: workspace.to_string(),
                owner: None,
            }],
        }
    }

    fn allowed() -> Decision {
        Decision {
            outcome: Outcome::Allowed,
            chain: Vec::new(),
        }
    }

    fn event(kind: &str, org: Uuid, workspace: Option<Uuid>, subject: Uuid) -> Event {
        Event {
            position: 1,
            id: Uuid::new_v4(),
            kind: kind.to_owned(),
            time: Timestamp::UNIX_EPOCH,
            org_id: org,
            workspace_id: workspace,
            subject_type: "principal".to_owned(),
            subject_id: subject,
            seq: 1,
            actor: String::new(),
            data: String::new(),
            schema: 1,
        }
    }

    #[test]
    fn an_entry_is_served_for_less_than_its_time_to_live() {
        let cache = Cache::default();
        let k = key(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Verb::Use);
        let at = Instant::now();
        cache.put(k.clone(), S, allowed(), at, None);
        assert_eq!(
            cache.get(&k, S, at + Duration::from_millis(4_999)),
            Some(allowed())
        );
        assert_eq!(cache.get(&k, S, at + TTL), None);
        assert!(cache.is_empty(), "an expired entry read is removed");
    }

    #[test]
    fn an_entry_of_another_stamp_is_not_served_and_is_removed() {
        let k = key(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Verb::Use);
        let at = Instant::now();
        for newer in [
            Stamp {
                permissions: S.permissions + 1,
                ..S
            },
            Stamp {
                principal: S.principal + 1,
                ..S
            },
            Stamp {
                principal_version: S.principal_version + 1,
                ..S
            },
        ] {
            let cache = Cache::default();
            cache.put(k.clone(), S, allowed(), at, None);
            assert_eq!(cache.get(&k, newer, at), None, "{newer:?}");
            assert!(cache.is_empty(), "{newer:?}: the stale entry is removed");
        }
    }

    #[test]
    fn the_time_to_live_is_never_above_five_seconds() {
        let cache = Cache::new(Duration::from_secs(60));
        let k = key(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Verb::Read);
        let at = Instant::now();
        cache.put(k.clone(), S, allowed(), at, None);
        assert_eq!(cache.get(&k, S, at + TTL), None);
    }

    #[test]
    fn manage_is_never_kept_or_served() {
        let cache = Cache::default();
        let k = key(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Verb::Manage);
        let at = Instant::now();
        cache.put(k.clone(), S, allowed(), at, None);
        assert!(cache.is_empty());
        assert_eq!(cache.get(&k, S, at), None);
    }

    #[test]
    fn a_put_removes_expired_entries() {
        let cache = Cache::default();
        let at = Instant::now();
        cache.put(
            key(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Verb::Use),
            S,
            allowed(),
            at,
            None,
        );
        cache.put(
            key(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Verb::Use),
            S,
            allowed(),
            at + TTL,
            None,
        );
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn the_cache_never_holds_more_than_its_capacity() {
        let cache = Cache::with_capacity(TTL, 3);
        let at = Instant::now();
        let keys: Vec<Key> = (0..10)
            .map(|_| key(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Verb::Use))
            .collect();
        for (n, k) in (0_u64..).zip(&keys) {
            cache.put(k.clone(), S, allowed(), at + Duration::from_millis(n), None);
            assert!(cache.len() <= 3, "after put {n}: {}", cache.len());
        }
        assert_eq!(
            cache.get(&keys[0], S, at),
            Some(allowed()),
            "a kept entry stays"
        );
        assert_eq!(
            cache.get(&keys[9], S, at),
            None,
            "a put into a full cache keeps nothing"
        );
        cache.put(
            keys[1].clone(),
            S,
            allowed(),
            at + Duration::from_millis(20),
            None,
        );
        assert_eq!(cache.len(), 3, "a kept key is refreshed in place");
        // Past the time to live the next put sweeps, and there is room again.
        cache.put(keys[9].clone(), S, allowed(), at + TTL + SWEEP, None);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get(&keys[9], S, at + TTL + SWEEP), Some(allowed()));
    }

    #[test]
    fn a_key_longer_than_key_bytes_is_never_kept() {
        let cache = Cache::default();
        let at = Instant::now();
        let (org, ws, me) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let with_id = |len: usize| {
            let mut k = key(org, ws, me, Verb::Read);
            let room = len - k.path[0].id.len();
            k.path.push(Node {
                kind: Kind::Table,
                id: "t".repeat(room),
                owner: None,
            });
            k
        };
        let (longest, longer) = (with_id(KEY_BYTES), with_id(KEY_BYTES + 1));
        cache.put(longest.clone(), S, allowed(), at, None);
        cache.put(longer.clone(), S, allowed(), at, None);
        assert_eq!(cache.get(&longest, S, at), Some(allowed()));
        assert_eq!(cache.get(&longer, S, at), None);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn a_put_sweeps_at_most_once_per_interval() {
        let cache = Cache::with_capacity(Duration::from_millis(100), 10);
        let at = Instant::now();
        let first = key(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Verb::Use);
        cache.put(first, S, allowed(), at, None);
        let later = at + Duration::from_millis(500);
        cache.put(
            key(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Verb::Use),
            S,
            allowed(),
            later,
            None,
        );
        assert_eq!(cache.len(), 2, "no sweep within SWEEP of the last one");
        cache.put(
            key(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Verb::Use),
            S,
            allowed(),
            at + SWEEP,
            None,
        );
        assert_eq!(
            cache.len(),
            1,
            "the sweep after SWEEP drops both expired entries"
        );
    }

    #[test]
    fn grant_and_membership_events_drop_their_workspace_or_their_organization() {
        let (org, other_org) = (Uuid::new_v4(), Uuid::new_v4());
        let (w1, w2) = (Uuid::new_v4(), Uuid::new_v4());
        let p = Uuid::new_v4();
        let at = Instant::now();
        for kind in [
            "grant.changed",
            "grant.revoked",
            "membership.ended",
            "role.changed",
            "policy.created",
            "policy.deleted",
            "policy.block_released",
            "tag.assignment_changed",
            "tag.deleted",
        ] {
            let cache = Cache::default();
            let (k1, k2, k3) = (
                key(org, w1, p, Verb::Read),
                key(org, w2, p, Verb::Read),
                key(other_org, w1, p, Verb::Read),
            );
            for k in [&k1, &k2, &k3] {
                cache.put(k.clone(), S, allowed(), at, None);
            }
            cache.on_event(&event(kind, org, Some(w1), Uuid::new_v4()));
            assert_eq!(cache.get(&k1, S, at), None, "{kind}");
            assert!(
                cache.get(&k2, S, at).is_some(),
                "{kind}: another workspace stays"
            );
            assert!(
                cache.get(&k3, S, at).is_some(),
                "{kind}: another organization stays"
            );
            cache.on_event(&event(kind, org, None, Uuid::new_v4()));
            assert_eq!(
                cache.get(&k2, S, at),
                None,
                "{kind}: an organization's event"
            );
            assert!(cache.get(&k3, S, at).is_some(), "{kind}");
        }
    }

    #[test]
    fn a_removed_team_member_drops_the_organization() {
        let cache = Cache::default();
        let (org, w) = (Uuid::new_v4(), Uuid::new_v4());
        let k = key(org, w, Uuid::new_v4(), Verb::Run);
        let other = key(Uuid::new_v4(), w, Uuid::new_v4(), Verb::Run);
        let at = Instant::now();
        cache.put(k.clone(), S, allowed(), at, None);
        cache.put(other.clone(), S, allowed(), at, None);
        cache.on_event(&event(
            "team.member_removed",
            org,
            Some(Uuid::new_v4()),
            Uuid::new_v4(),
        ));
        assert_eq!(cache.get(&k, S, at), None);
        assert!(cache.get(&other, S, at).is_some());
    }

    #[test]
    fn a_state_change_drops_every_entry_of_the_principal_only() {
        let cache = Cache::default();
        let (org, w1, w2) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (p, q) = (Uuid::new_v4(), Uuid::new_v4());
        let at = Instant::now();
        let gone = [key(org, w1, p, Verb::Use), key(org, w2, p, Verb::Run)];
        let kept = key(org, w1, q, Verb::Use);
        for k in gone.iter().chain([&kept]) {
            cache.put(k.clone(), S, allowed(), at, None);
        }
        cache.on_event(&event("principal.state_changed", org, None, p));
        for k in &gone {
            assert_eq!(cache.get(k, S, at), None);
        }
        assert!(cache.get(&kept, S, at).is_some());
    }

    #[test]
    fn other_events_drop_nothing_and_clear_drops_all() {
        let cache = Cache::default();
        let (org, w) = (Uuid::new_v4(), Uuid::new_v4());
        let k = key(org, w, Uuid::new_v4(), Verb::Use);
        let at = Instant::now();
        cache.put(k.clone(), S, allowed(), at, None);
        cache.on_event(&event("run.finished", org, Some(w), Uuid::new_v4()));
        assert!(cache.get(&k, S, at).is_some());
        cache.clear();
        assert!(cache.is_empty());
    }
}
