// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The event sink suite: an [`EventSink`] implementation is accepted when it passes.
//!
//! The trait only writes, so the caller says how to read back what the sink holds: each stored event as the JSON
//! object its [`ProductEvent`] serializes to, in any order. A sink may keep or drop a repeated `event_id`.

use std::collections::BTreeMap;

use krishiv_platform_ext::EventSink;
use krishiv_platform_types::events::{ActorKind, ProductEvent, SCHEMA_VERSION, Source};
use uuid::Uuid;

use crate::{Error, ensure};

/// An event with every column filled or, for `bare`, every optional column empty.
fn event(n: u128, bare: bool) -> ProductEvent {
    let at = jiff::Timestamp::constant(1_800_000_000, 5_000);
    let some = |value: &str| (!bare).then(|| value.to_owned());
    ProductEvent {
        event_id: Uuid::from_u128(n),
        occurred_at: at,
        received_at: at,
        event: "flag.changed",
        source: Source::Api,
        org_id: "org_suite".to_owned(),
        workspace_id: some("ws_suite"),
        actor: "a1".to_owned(),
        actor_kind: ActorKind::Person,
        session: some("5e"),
        route: some("/api/v1/flags/{key}"),
        status: (!bare).then_some(200),
        duration_ms: (!bare).then_some(12),
        client_version: some("0.2.0 \"quoted\"\nsecond line"),
        props: if bare {
            BTreeMap::new()
        } else {
            BTreeMap::from([("change".to_owned(), "updated".to_owned())])
        },
        schema_version: SCHEMA_VERSION,
    }
}

/// Runs the suite on `sink`, which holds no event yet. `read` returns what it holds.
///
/// # Errors
/// The first step the implementation failed.
pub async fn event_sink_suite<S: EventSink + ?Sized>(
    sink: &S,
    read: impl AsyncFn() -> Result<Vec<serde_json::Value>, Error>,
) -> Result<(), Error> {
    let first = [event(1, false), event(2, true)];
    let second = [event(3, false)];
    let batches: [(&str, &[ProductEvent]); 4] = [
        ("a batch", &first),
        ("an empty batch", &[]),
        ("a second batch", &second),
        ("a repeated batch", &first),
    ];
    let mut written: Vec<serde_json::Value> = Vec::new();
    for (step, batch) in batches {
        sink.write(batch)
            .await
            .map_err(|error| format!("{step}: {error}"))?;
        for event in batch {
            written.push(serde_json::to_value(event)?);
        }
        let held = read().await?;
        ensure(
            written.iter().all(|event| held.contains(event)),
            format!("{step}: an event written is not held"),
        )?;
        ensure(
            held.iter().all(|event| written.contains(event)),
            format!("{step}: an event is held that was not written"),
        )?;
    }
    Ok(())
}
