// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The snapshots that streams find their position by.
//!
//! A stream that appends to a table leaves a mark in the summary of each snapshot it commits. When it starts again it
//! walks from the head of its branch, parent by parent, to its newest mark, and goes on after it. Without that mark,
//! or with a gap before it, the stream would write rows a second time. So on every branch each snapshot from the head
//! to the newest mark of each stream stays, however long ago the stream last wrote: a paused stream looks the same as
//! one that is gone.
//!
//! The commit path's hook (h) and the snapshot expiry both ask [`pins`], so they cannot differ.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::metadata::TableMetadata;

/// The mark of a load: `ingest/v1/<stream>/<number>`. Any other key belongs to one statement and marks no stream.
const KEY: &str = "krishiv.idempotency-key";
const INGEST: &str = "ingest/v1/";
/// The three that together mark a streaming query's commit.
const QUERY: &str = "krishiv.query-id";
const SINK: &str = "krishiv.sink-id";
const EPOCH: &str = "krishiv.epoch";

/// The snapshots no commit may remove for a stream's sake, each with the stream that holds it.
#[must_use]
pub fn pins(meta: &TableMetadata) -> BTreeMap<i64, String> {
    let marks: BTreeMap<i64, Vec<String>> = meta
        .as_map()
        .get("snapshots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let id = s.get("snapshot-id").and_then(Value::as_i64)?;
            let found = streams(s.get("summary")?);
            (!found.is_empty()).then_some((id, found))
        })
        .collect();
    let mut pins = BTreeMap::new();
    if marks.is_empty() {
        return pins;
    }
    for head in heads(meta) {
        let line = line(meta, head);
        let mut seen = BTreeSet::new();
        // From the head back: the first mark of a stream is its newest one, and holds all that is newer.
        let mut waiting = Vec::new();
        for id in line {
            waiting.push(id);
            for stream in marks.get(&id).into_iter().flatten() {
                if seen.insert(stream) {
                    for id in waiting.drain(..) {
                        pins.entry(id).or_insert_with(|| stream.clone());
                    }
                }
            }
        }
    }
    pins
}

/// The head of `main` and of every other branch, each once. A ref that does not say what it is counts as a branch.
pub(crate) fn heads(meta: &TableMetadata) -> BTreeSet<i64> {
    let refs = meta.as_map().get("refs").and_then(Value::as_object);
    refs.into_iter()
        .flatten()
        .filter(|(_, r)| r.get("type").and_then(Value::as_str) != Some("tag"))
        .filter_map(|(_, r)| r.get("snapshot-id").and_then(Value::as_i64))
        .chain(meta.current_snapshot_id())
        .collect()
}

/// A snapshot and its ancestors, newest first, as far as the metadata holds them.
pub(crate) fn line(meta: &TableMetadata, head: i64) -> Vec<i64> {
    let int = |s: &Value, key: &str| s.get(key).and_then(Value::as_i64);
    let snapshots = meta.as_map().get("snapshots").and_then(Value::as_array);
    let mut parents: BTreeMap<i64, Option<i64>> = snapshots
        .into_iter()
        .flatten()
        .filter_map(|s| Some((int(s, "snapshot-id")?, int(s, "parent-snapshot-id"))))
        .collect();
    let mut line = Vec::new();
    let mut next = Some(head);
    // Each snapshot is taken out of the map, so a parent cycle in a bad file ends too.
    while let Some((id, parent)) = next.and_then(|id| Some((id, parents.remove(&id)?))) {
        line.push(id);
        next = parent;
    }
    line
}

/// The streams whose mark this summary carries.
fn streams(summary: &Value) -> Vec<String> {
    let text = |key: &str| summary.get(key).and_then(Value::as_str);
    let mut found = Vec::new();
    if let Some(key) = text(KEY).filter(|key| key.starts_with(INGEST)) {
        found.push(match key.rsplit_once('/') {
            Some((stream, _)) if stream.len() > INGEST.len() => stream.to_owned(),
            _ => key.to_owned(),
        });
    }
    if let (Some(query), Some(sink), Some(_)) = (text(QUERY), text(SINK), text(EPOCH)) {
        found.push(format!("{query}/{sink}"));
    }
    found
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn load(stream: &str, n: i64) -> Value {
        json!({KEY: format!("ingest/v1/{stream}/{n}")})
    }

    fn epoch(query: &str, sink: &str, n: i64) -> Value {
        json!({QUERY: query, SINK: sink, EPOCH: n.to_string()})
    }

    /// Snapshots as `(id, parent, summary)` and refs as `(name, type, id)`.
    fn table(snapshots: &[(i64, Option<i64>, Value)], refs: &[(&str, &str, i64)]) -> TableMetadata {
        let list: Vec<Value> = snapshots
            .iter()
            .map(|(id, parent, summary)| {
                json!({"snapshot-id": id, "parent-snapshot-id": parent, "summary": summary})
            })
            .collect();
        let refs: serde_json::Map<String, Value> = refs
            .iter()
            .map(|(name, kind, id)| ((*name).to_owned(), json!({"snapshot-id": id, "type": kind})))
            .collect();
        let current = refs.get("main").map(|r| r["snapshot-id"].clone());
        TableMetadata::from_value(
            json!({"snapshots": list, "refs": refs, "current-snapshot-id": current}),
        )
        .expect("an object")
    }

    fn held(meta: &TableMetadata) -> Vec<i64> {
        pins(meta).into_keys().collect()
    }

    #[test]
    fn each_kind_of_stream_holds_from_its_newest_mark_to_the_head() {
        for (older, newer) in [
            (load("a", 1), load("a", 2)),
            (epoch("q", "s", 1), epoch("q", "s", 2)),
        ] {
            let meta = table(
                &[
                    (1, None, older),
                    (2, Some(1), newer),
                    (3, Some(2), json!({})),
                    (4, Some(3), json!({})),
                ],
                &[("main", "branch", 4)],
            );
            assert_eq!(held(&meta), [2, 3, 4]);
        }
        let one_kind = table(
            &[
                (1, None, load("a", 1)),
                (2, Some(1), load("a", 2)),
                (3, Some(2), json!({})),
            ],
            &[("main", "branch", 3)],
        );
        assert_eq!(held(&one_kind), [2, 3]);
        assert_eq!(pins(&one_kind)[&3], "ingest/v1/a");
    }

    #[test]
    fn the_stream_that_wrote_longest_ago_holds_the_most() {
        let meta = table(
            &[
                (1, None, load("old", 9)),
                (2, Some(1), epoch("q", "one", 1)),
                (3, Some(2), epoch("q", "two", 1)),
                (4, Some(3), load("new", 1)),
            ],
            &[("main", "branch", 4)],
        );
        assert_eq!(held(&meta), [1, 2, 3, 4]);
        let names: Vec<String> = pins(&meta).into_values().collect();
        assert_eq!(names, ["ingest/v1/old", "q/one", "q/two", "ingest/v1/new"]);
    }

    #[test]
    fn a_statements_key_and_half_a_mark_hold_nothing() {
        let half = json!({QUERY: "q", EPOCH: "1"});
        let meta = table(
            &[
                (1, None, json!({KEY: "3f0c"})),
                (2, Some(1), half),
                (3, Some(2), json!({})),
            ],
            &[("main", "branch", 3)],
        );
        assert!(held(&meta).is_empty());
    }

    #[test]
    fn a_stream_holds_on_each_branch_and_a_tag_is_none() {
        let meta = table(
            &[
                (1, None, load("a", 1)),
                (2, Some(1), load("a", 2)),
                (3, Some(1), json!({})),
                (4, None, load("b", 1)),
            ],
            &[
                ("main", "branch", 2),
                ("dev", "branch", 3),
                ("v1", "tag", 4),
            ],
        );
        // On `main` the second mark is the newest, on `dev` the first is.
        assert_eq!(held(&meta), [1, 2, 3]);
    }

    #[test]
    fn a_loop_of_parents_ends() {
        let meta = table(
            &[(1, Some(2), load("a", 1)), (2, Some(1), json!({}))],
            &[("main", "branch", 2)],
        );
        assert_eq!(held(&meta), [1, 2]);
    }
}
