// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The bounded queue between the product-analytics emitters and the event sink (FA-1 E1). An emitter never waits: a
//! full queue drops the event and counts it. A batch the sink does not take is dropped and counted too, so a sink
//! that is down never grows the queue or a request's time.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use krishiv_platform_ext::EventSink;
use krishiv_platform_types::events::ProductEvent;

use crate::Metrics;

/// How often the held events are written.
pub const EVENT_FLUSH_EVERY: Duration = Duration::from_secs(60);

/// The events an install's queue holds at most, and so the largest batch.
pub const EVENT_QUEUE_CAPACITY: usize = 10_000;

/// The events that wait for the next write.
#[derive(Debug)]
pub struct EventQueue {
    held: Mutex<Vec<ProductEvent>>,
    capacity: usize,
    metrics: Arc<Metrics>,
}

impl EventQueue {
    /// An empty queue that holds `capacity` events at most and counts what it drops in `metrics`.
    #[must_use]
    pub fn new(capacity: usize, metrics: Arc<Metrics>) -> Self {
        Self {
            held: Mutex::new(Vec::new()),
            capacity,
            metrics,
        }
    }

    fn held(&self) -> MutexGuard<'_, Vec<ProductEvent>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Holds `event` for the next write, or drops and counts it when the queue is full.
    pub fn record(&self, event: ProductEvent) {
        let mut held = self.held();
        if held.len() < self.capacity {
            held.push(event);
        } else {
            self.metrics.product_events_dropped(1);
        }
    }

    /// Writes what is held as one batch. A batch `sink` does not take is dropped and counted.
    pub async fn flush(&self, sink: &dyn EventSink) {
        let batch = std::mem::take(&mut *self.held());
        if batch.is_empty() {
            return;
        }
        if let Err(error) = sink.write(&batch).await {
            self.metrics
                .product_events_dropped(u64::try_from(batch.len()).unwrap_or(u64::MAX));
            tracing::warn!(cause = %error, "a batch of product events was not written");
        }
    }

    /// Flushes to `sink` every [`EVENT_FLUSH_EVERY`]; when `stop` ends, writes what is still held and returns. A
    /// write under way is never cut short.
    pub async fn run(
        self: Arc<Self>,
        sink: Arc<dyn EventSink>,
        stop: impl Future<Output = ()> + Send,
    ) {
        let mut stop = std::pin::pin!(stop);
        let mut every = tokio::time::interval(EVENT_FLUSH_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = every.tick() => self.flush(sink.as_ref()).await,
                () = &mut stop => break,
            }
        }
        self.flush(sink.as_ref()).await;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, PoisonError};

    use jiff::Timestamp;
    use krishiv_platform_ext::{EventSinkError, EventWrite};
    use krishiv_platform_types::events::{ActorKind, ProductEvent, SCHEMA_VERSION, Source};
    use uuid::Uuid;

    use super::*;

    #[derive(Default)]
    struct Sink {
        down: bool,
        batches: Mutex<Vec<Vec<String>>>,
    }

    impl Sink {
        fn batches(&self) -> Vec<Vec<String>> {
            self.batches
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl EventSink for Sink {
        fn write<'a>(&'a self, batch: &'a [ProductEvent]) -> EventWrite<'a> {
            Box::pin(async move {
                if self.down {
                    return Err(EventSinkError::Unavailable("down".to_owned()));
                }
                let orgs = batch.iter().map(|event| event.org_id.clone()).collect();
                self.batches
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(orgs);
                Ok(())
            })
        }
    }

    fn event(org: &str) -> ProductEvent {
        ProductEvent {
            event_id: Uuid::now_v7(),
            occurred_at: Timestamp::UNIX_EPOCH,
            received_at: Timestamp::UNIX_EPOCH,
            event: "api.request",
            source: Source::Api,
            org_id: org.to_owned(),
            workspace_id: None,
            actor: "a".to_owned(),
            actor_kind: ActorKind::Person,
            session: None,
            route: None,
            status: None,
            duration_ms: None,
            client_version: None,
            props: BTreeMap::new(),
            schema_version: SCHEMA_VERSION,
        }
    }

    fn dropped(metrics: &Metrics, count: u64) -> bool {
        metrics.render().contains(&format!(
            "\nkrishiv_platform_product_events_dropped_total {count}\n"
        ))
    }

    #[tokio::test]
    async fn a_full_queue_drops_and_counts() {
        let metrics = Arc::new(Metrics::new());
        let queue = EventQueue::new(2, Arc::clone(&metrics));
        for org in ["one", "two", "three"] {
            queue.record(event(org));
        }
        assert!(dropped(&metrics, 1), "{}", metrics.render());
        let sink = Sink::default();
        queue.flush(&sink).await;
        assert_eq!(sink.batches(), [["one", "two"]]);
    }

    #[tokio::test]
    async fn a_flush_takes_what_is_held_and_an_empty_queue_writes_nothing() {
        let queue = EventQueue::new(2, Arc::new(Metrics::new()));
        let sink = Sink::default();
        queue.flush(&sink).await;
        queue.record(event("one"));
        queue.flush(&sink).await;
        queue.flush(&sink).await;
        assert_eq!(sink.batches(), [["one"]]);
    }

    #[tokio::test]
    async fn a_batch_the_sink_does_not_take_is_counted_as_dropped() {
        let metrics = Arc::new(Metrics::new());
        let queue = EventQueue::new(8, Arc::clone(&metrics));
        queue.record(event("one"));
        queue.record(event("two"));
        let sink = Sink {
            down: true,
            ..Sink::default()
        };
        queue.flush(&sink).await;
        assert!(dropped(&metrics, 2), "{}", metrics.render());
        queue.flush(&Sink::default()).await;
        assert!(dropped(&metrics, 2), "{}", metrics.render());
    }

    #[tokio::test(start_paused = true)]
    async fn the_flusher_writes_one_batch_a_period() {
        let queue = Arc::new(EventQueue::new(8, Arc::new(Metrics::new())));
        let sink = Arc::new(Sink::default());
        let held: Arc<dyn EventSink> = sink.clone();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let flusher = tokio::spawn(Arc::clone(&queue).run(held, async {
            let _ = stopped.await;
        }));
        tokio::task::yield_now().await;
        queue.record(event("one"));
        queue.record(event("two"));
        tokio::time::sleep(EVENT_FLUSH_EVERY / 2).await;
        assert!(sink.batches().is_empty());
        tokio::time::sleep(EVENT_FLUSH_EVERY).await;
        assert_eq!(sink.batches(), [["one", "two"]]);
        queue.record(event("three"));
        assert!(stop.send(()).is_ok(), "the flusher waits");
        assert!(flusher.await.is_ok(), "the flusher ends");
        assert_eq!(sink.batches(), [vec!["one", "two"], vec!["three"]]);
    }
}
