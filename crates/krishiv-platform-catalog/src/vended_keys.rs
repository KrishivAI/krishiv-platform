// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The writer of `vended_keys`: every storage key that is cut, and every later
//! hand-out of it from the cutter's cache, is in the database before the key leaves `platformd`.
//!
//! One task takes the records of all requests from a bounded queue and writes them in groups: what arrives within
//! [`FLUSH_AFTER`] of the first, at most [`FLUSH_ENTRIES`]. Row security ties a write to one organization, so a group
//! is one transaction per organization, at most [`FLUSHES`] at a time and one of them per organization, so one
//! organization's wait holds up no other's group. The hand-outs of one key in a group are one row.
//! [`KeyRecords::record`] returns after its own group's commit.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_ext::storage::{KeyCut, KeyRecorder, RecordError};
use krishiv_platform_store::{Store, StoreError};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};
use uuid::Uuid;

/// How long a group waits for more records after its first.
pub const FLUSH_AFTER: Duration = Duration::from_millis(10);

/// The most records in one group.
pub const FLUSH_ENTRIES: usize = 500;

/// The most transactions of this writer at a time.
pub const FLUSHES: usize = 4;

/// The longest a caller waits for its record, and the longest one transaction may take. Past it the key is not
/// handed out.
pub const RECORD_WAIT: Duration = Duration::from_secs(5);

/// Records waiting for a group; a caller past them waits for a place, inside [`RECORD_WAIT`].
const QUEUE: usize = 2 * FLUSH_ENTRIES;

/// The most records of one organization that wait for its transactions; a caller past them is refused at once, so an
/// organization whose writes are slow takes no more memory and no place in the queue the others use.
const WAITING: usize = 8 * FLUSH_ENTRIES;

/// Why a key's record is not in the database, so the key is not handed out.
#[derive(Debug, Clone, thiserror::Error)]
pub enum KeyRecordError {
    /// The request's organization is not an id, so the row would belong to nobody.
    #[error("the key request names no organization id")]
    Organization,
    /// No commit within [`RECORD_WAIT`].
    #[error("the record of a storage key was not written in time")]
    TimedOut,
    /// The writer has stopped (the process is ending).
    #[error("the writer of storage key records has stopped")]
    Stopped,
    /// The database refused the group this record was in.
    #[error("the record of a storage key was refused by the database")]
    Refused(#[source] Arc<StoreError>),
}

/// One record and the caller that waits for it.
#[derive(Debug)]
struct Entry {
    org_id: Uuid,
    cut: KeyCut,
    done: oneshot::Sender<Result<(), KeyRecordError>>,
}

/// The recorder `sts` backends are given: one per `platformd`, cloned into each. Its task ends when the last clone is
/// dropped, after writing what it had taken.
#[derive(Debug, Clone)]
pub struct KeyRecords {
    entries: mpsc::Sender<Entry>,
}

impl KeyRecords {
    /// Starts the writer's task on the current runtime, writing through `store`.
    #[must_use]
    pub fn start(store: Store) -> Self {
        let (entries, taken) = mpsc::channel(QUEUE);
        tokio::spawn(write_groups(store, taken));
        Self { entries }
    }
}

impl KeyRecorder for KeyRecords {
    async fn record(&self, cut: KeyCut) -> Result<(), RecordError> {
        let org_id =
            Uuid::parse_str(&cut.request.org_id).map_err(|_| KeyRecordError::Organization)?;
        let (done, written) = oneshot::channel();
        let wait = async {
            self.entries
                .send(Entry { org_id, cut, done })
                .await
                .map_err(|_| KeyRecordError::Stopped)?;
            written.await.map_err(|_| KeyRecordError::Stopped)?
        };
        timeout(RECORD_WAIT, wait)
            .await
            .map_err(|_| KeyRecordError::TimedOut)??;
        Ok(())
    }
}

/// The records of each organization that wait for a transaction, and the order in which organizations get one.
#[derive(Debug, Default)]
struct Waiting {
    records: HashMap<Uuid, Vec<Entry>>,
    /// Organizations with records and no transaction, the longest waiting first.
    ready: VecDeque<Uuid>,
    /// The organization of each running transaction.
    writing: HashMap<tokio::task::Id, Uuid>,
}

impl Waiting {
    /// Adds a record. An organization has at most [`WAITING`] callers waiting: one past them is answered at once.
    fn add(&mut self, entry: Entry) {
        let org_id = entry.org_id;
        let records = self.records.entry(org_id).or_default();
        if records.len() >= WAITING {
            records.retain(|waiting| !waiting.done.is_closed());
        }
        if records.len() >= WAITING {
            let _ = entry.done.send(Err(KeyRecordError::TimedOut));
            return;
        }
        // Empty can also mean that every caller of a ready organization gave up: it is queued once.
        if records.is_empty()
            && !self.writing.values().any(|org| *org == org_id)
            && !self.ready.contains(&org_id)
        {
            self.ready.push_back(org_id);
        }
        records.push(entry);
    }

    /// Starts transactions for the organizations that are ready, while there is room.
    fn start(&mut self, store: &Store, flushes: &mut JoinSet<()>) {
        while flushes.len() < FLUSHES {
            let Some(org_id) = self.ready.pop_front() else {
                return;
            };
            let Some(mut group) = self.records.remove(&org_id) else {
                continue;
            };
            // What is over one transaction's size waits for this organization's next one.
            if group.len() > FLUSH_ENTRIES {
                self.records.insert(org_id, group.split_off(FLUSH_ENTRIES));
            }
            let store = store.clone();
            let task = flushes.spawn(async move { write_group(&store, org_id, group).await });
            self.writing.insert(task.id(), org_id);
        }
    }

    /// A transaction's task has ended: its organization is ready again if more records came meanwhile.
    fn ended(&mut self, task: tokio::task::Id) {
        if let Some(org_id) = self.writing.remove(&task)
            && self.records.contains_key(&org_id)
        {
            self.ready.push_back(org_id);
        }
    }
}

/// The task: takes groups until every [`KeyRecords`] is gone.
async fn write_groups(store: Store, mut entries: mpsc::Receiver<Entry>) {
    let mut waiting = Waiting::default();
    let mut flushes = JoinSet::new();
    let mut open = true;
    while open || !flushes.is_empty() {
        tokio::select! {
            first = entries.recv(), if open => {
                let Some(first) = first else {
                    open = false;
                    continue;
                };
                waiting.add(first);
                let until = Instant::now() + FLUSH_AFTER;
                for _ in 1..FLUSH_ENTRIES {
                    match timeout_at(until, entries.recv()).await {
                        Ok(Some(entry)) => waiting.add(entry),
                        Ok(None) | Err(_) => break,
                    }
                }
            }
            Some(ended) = flushes.join_next_with_id() => {
                waiting.ended(ended.map_or_else(|e| e.id(), |(id, ())| id));
            }
        }
        waiting.start(&store, &mut flushes);
    }
}

/// Writes one organization's group and answers its callers. A caller that has given up is left out: it handed
/// nothing out.
async fn write_group(store: &Store, org_id: Uuid, mut group: Vec<Entry>) {
    group.retain(|entry| !entry.done.is_closed());
    if group.is_empty() {
        return;
    }
    let rows = Rows::of(group.iter().map(|entry| &entry.cut));
    let written = match timeout(RECORD_WAIT, rows.write(store, org_id)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(KeyRecordError::Refused(Arc::new(e))),
        Err(_) => Err(KeyRecordError::TimedOut),
    };
    for entry in group {
        // A caller that stopped waiting meanwhile: its key has a record and was not handed out.
        let _ = entry.done.send(written.clone());
    }
}

/// One key's part of a group: its record, the hand-outs from the cache and the last of them.
struct Row<'a> {
    cut: &'a KeyCut,
    handouts: i64,
    last_handed_at: Option<Timestamp>,
}

/// A group as the columns of one statement, a key once, in the order of the table's key: two transactions that write
/// the same keys lock them in the same order.
#[derive(Debug, Default, PartialEq, Eq)]
struct Rows {
    at: Vec<i64>,
    key_id: Vec<Uuid>,
    handouts: Vec<i64>,
    last_handed_at: Vec<Option<i64>>,
    principal_id: Vec<String>,
    object_id: Vec<String>,
    mode: Vec<String>,
    prefix: Vec<String>,
    expires_at: Vec<i64>,
    compute_member: Vec<Option<String>>,
    support_id: Vec<String>,
}

impl Rows {
    fn of<'a>(cuts: impl Iterator<Item = &'a KeyCut>) -> Self {
        let mut keys: BTreeMap<(i64, Uuid), Row<'a>> = BTreeMap::new();
        for cut in cuts {
            let row = keys
                .entry((cut.at.as_microsecond(), cut.key_id))
                .or_insert(Row {
                    cut,
                    handouts: 0,
                    last_handed_at: None,
                });
            row.handouts += i64::from(cut.handed_again_at.is_some());
            row.last_handed_at = row.last_handed_at.max(cut.handed_again_at);
        }
        let mut rows = Self::default();
        for ((at, key_id), row) in keys {
            let request = &row.cut.request;
            rows.at.push(at);
            rows.key_id.push(key_id);
            rows.handouts.push(row.handouts);
            rows.last_handed_at
                .push(row.last_handed_at.map(Timestamp::as_microsecond));
            rows.principal_id.push(request.principal_id.clone());
            rows.object_id.push(request.object_id.clone());
            rows.mode.push(request.mode.as_str().to_owned());
            rows.prefix.push(request.prefix.to_string());
            rows.expires_at.push(row.cut.expires_at.as_microsecond());
            rows.compute_member.push(request.member_id.clone());
            rows.support_id.push(request.support_id.clone());
        }
        rows
    }

    /// Writes the rows in one transaction of `org_id`. A hand-out finds its key's row and adds to it.
    async fn write(self, store: &Store, org_id: Uuid) -> Result<(), StoreError> {
        let mut tx = store.organization(org_id).await?;
        sqlx::query(
            "INSERT INTO vended_keys (org_id, at, key_id, handouts, last_handed_at, principal_id, object_id, mode, \
                                      prefix, expires_at, compute_member, support_id) \
             SELECT $1, timestamptz 'epoch' + k.at * interval '1 microsecond', k.key_id, k.handouts, \
                    timestamptz 'epoch' + k.last_handed_at * interval '1 microsecond', k.principal_id, k.object_id, \
                    k.mode, k.prefix, timestamptz 'epoch' + k.expires_at * interval '1 microsecond', \
                    k.compute_member, k.support_id \
             FROM unnest($2::bigint[], $3::uuid[], $4::bigint[], $5::bigint[], $6::text[], $7::text[], $8::text[], \
                         $9::text[], $10::bigint[], $11::text[], $12::text[]) \
                  AS k (at, key_id, handouts, last_handed_at, principal_id, object_id, mode, prefix, expires_at, \
                        compute_member, support_id) \
             ORDER BY k.at, k.key_id \
             ON CONFLICT (org_id, at, key_id) DO UPDATE \
             SET handouts = vended_keys.handouts + excluded.handouts, \
                 last_handed_at = greatest(vended_keys.last_handed_at, excluded.last_handed_at)",
        )
        .bind(org_id)
        .bind(self.at)
        .bind(self.key_id)
        .bind(self.handouts)
        .bind(self.last_handed_at)
        .bind(self.principal_id)
        .bind(self.object_id)
        .bind(self.mode)
        .bind(self.prefix)
        .bind(self.expires_at)
        .bind(self.compute_member)
        .bind(self.support_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }
}
