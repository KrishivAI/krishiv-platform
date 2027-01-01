// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The product events' wiring: the recorder the router takes, its queue and sink, and the task that writes them.

use std::future::Future;
use std::sync::Arc;

use krishiv_platform_api::Metrics;
use krishiv_platform_api::analytics_switch::{ANALYTICS_SWITCH_TTL, AnalyticsSwitch};
use krishiv_platform_api::emit::Events;
use krishiv_platform_api::product_events::{EVENT_QUEUE_CAPACITY, EventQueue};
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::{EventSink, StagingEventSink};
use krishiv_platform_store::Store;
use krishiv_platform_store::install::analytics_actor_key;

use super::{ServeConfig, ServeError, step};
use crate::ext::Extensions;

/// The router's recorder, the queue it fills and the sink `run` writes it to.
pub(super) type ProductEvents = (Arc<Events>, Arc<EventQueue>, Arc<dyn EventSink>);

/// The edition's sink, else the staging folder of the storage root, on a folder or in the object store; `None`
/// without either. The install's actor key is read, or drawn on the first start.
pub(super) async fn product_events(
    config: &ServeConfig,
    ext: &Extensions,
    store: &Store,
    metrics: &Arc<Metrics>,
) -> Result<Option<ProductEvents>, ServeError> {
    let Some(sink) = (match &ext.events {
        Some(sink) => Some(Arc::clone(sink)),
        None => staging(config)?,
    }) else {
        return Ok(None);
    };
    let key = step("the product events' actor key", async {
        let mut tx = store.cross_organization().await?;
        let key = analytics_actor_key(&mut tx).await?;
        tx.commit().await?;
        Ok(key)
    })
    .await?;
    let queue = Arc::new(EventQueue::new(EVENT_QUEUE_CAPACITY, Arc::clone(metrics)));
    let switch = AnalyticsSwitch::new(store.clone(), ANALYTICS_SWITCH_TTL);
    let events = Arc::new(Events::new(switch, Arc::clone(&queue), key));
    Ok(Some((events, queue, sink)))
}

/// The sink over the storage root; `None` without one.
fn staging(config: &ServeConfig) -> Result<Option<Arc<dyn EventSink>>, ServeError> {
    let Some(root) = &config.storage_root else {
        return Ok(None);
    };
    if let Some(folder) = root.folder() {
        return Ok(Some(Arc::new(StagingEventSink::new(FolderBackend::new(
            folder,
        )))));
    }
    // `from_vars` has checked that a root in a bucket has its object store.
    let (Some(prefix), Some(object_store)) = (root.bucket_prefix(), &config.object_store) else {
        return Ok(None);
    };
    let files = object_store.open(prefix)?;
    Ok(Some(Arc::new(StagingEventSink::new(files))))
}

/// Writes what `queue` holds to `sink` until `stop`, then what is still held.
pub(super) async fn write(
    events: Option<(Arc<EventQueue>, Arc<dyn EventSink>)>,
    stop: impl Future<Output = ()> + Send + 'static,
) {
    match events {
        Some((queue, sink)) => queue.run(sink, stop).await,
        None => stop.await,
    }
}
