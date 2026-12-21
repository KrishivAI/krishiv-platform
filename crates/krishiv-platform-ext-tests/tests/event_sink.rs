// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The event sink suite on in-memory doubles: one that keeps what it is given, and broken ones that must fail.

use std::sync::{Mutex, PoisonError};

use krishiv_platform_ext::{EventSink, EventSinkError, EventWrite};
use krishiv_platform_ext_tests::{Error, ensure, event_sink_suite};
use krishiv_platform_types::events::ProductEvent;
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    /// Each batch replaces what was held.
    Replaces,
    /// Drops the last event of a batch.
    Drops,
    /// Refuses an empty batch.
    RefusesEmpty,
}

struct Memory {
    held: Mutex<Vec<Value>>,
    fault: Fault,
}

impl Memory {
    fn new(fault: Fault) -> Self {
        Self {
            held: Mutex::default(),
            fault,
        }
    }

    fn held(&self) -> Vec<Value> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl EventSink for Memory {
    fn write<'a>(&'a self, batch: &'a [ProductEvent]) -> EventWrite<'a> {
        Box::pin(async move {
            if self.fault == Fault::RefusesEmpty && batch.is_empty() {
                return Err(EventSinkError::Refused("empty".to_owned()));
            }
            let kept = batch.len() - usize::from(self.fault == Fault::Drops && !batch.is_empty());
            let rows = batch
                .iter()
                .take(kept)
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| EventSinkError::Refused(error.to_string()))?;
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            if self.fault == Fault::Replaces {
                held.clear();
            }
            held.extend(rows);
            Ok(())
        })
    }
}

async fn run(fault: Fault) -> Result<(), Error> {
    let sink = Memory::new(fault);
    // As a `dyn` sink, the way the server holds it.
    let dynamic: &dyn EventSink = &sink;
    event_sink_suite(dynamic, async || Ok(sink.held())).await
}

#[tokio::test]
async fn a_sink_that_keeps_every_event_passes() -> Result<(), Error> {
    run(Fault::None).await
}

#[tokio::test]
async fn a_sink_that_loses_events_or_refuses_an_empty_batch_fails() -> Result<(), Error> {
    for (fault, step) in [
        (Fault::Replaces, "an empty batch"),
        (Fault::Drops, "a batch"),
        (Fault::RefusesEmpty, "an empty batch"),
    ] {
        let failed = run(fault).await.err().map(|error| error.to_string());
        ensure(
            failed.as_deref().is_some_and(|text| text.starts_with(step)),
            format!("want a failure at {step}, got {failed:?}"),
        )?;
    }
    Ok(())
}
