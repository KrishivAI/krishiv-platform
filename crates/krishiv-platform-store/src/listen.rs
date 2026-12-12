// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Wake-ups from `LISTEN` for the loops that cross organizations: the store's own (the housekeeping loop, the
//! relay) and other modules' (the compute manager's reconcile loop).
//!
//! One task owns the listener and turns every notification into a [`Notify`] permit. A permit is kept once,
//! however many notifications arrive before the loop looks, so a burst of appends (Postgres folds repeats only
//! within one transaction) wakes a loop once, not once per append; and the listener is never cancelled in the
//! middle of a read. A cut connection also wakes the loop (it may have missed a notification); the task then
//! opens the listener again, at most once per `retry`. The loops keep their own tick, which is the guarantee.

use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::Store;

/// What [`Wakes::start_with`] calls with each notification's payload (`None`: the connection was cut).
pub type OnPayload = Arc<dyn Fn(Option<&str>) + Send + Sync>;

/// A running listener: [`Wakes::notified`] resolves after a notification (or a cut connection) since the last
/// time it resolved. Dropping it stops the task. Public for the API frame's waiting reads (an operation's
/// `wait_seconds`, API1-1): one listener per process and channel, never one per request.
#[derive(Debug)]
pub struct Wakes {
    notify: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Wakes {
    /// Listens on `channel` through the cross-organization pool. The first listener is open when this returns
    /// (if the database answered), so a notification sent after it is not missed by the loop's first pass.
    pub async fn start(store: &Store, channel: &'static str, retry: Duration) -> Self {
        Self::start_with(store, channel, retry, Arc::new(|_: Option<&str>| {})).await
    }

    /// As [`Wakes::start`], and `on` is called with each notification's payload before the wake, and with `None`
    /// when the connection was cut (a notification may have been missed: wake everything). For a reader that
    /// wakes only the waiters of the object a payload names (an operation's id).
    pub async fn start_with(
        store: &Store,
        channel: &'static str,
        retry: Duration,
        on: OnPayload,
    ) -> Self {
        let notify = Arc::new(Notify::new());
        let pool = store.cross_org_pool().clone();
        let wake = notify.clone();
        let mut first = open(&pool, channel).await;
        let task = tokio::spawn(async move {
            loop {
                let listener = match first.take() {
                    Some(l) => Some(l),
                    None => open(&pool, channel).await,
                };
                if let Some(mut l) = listener {
                    // `try_recv` answers `None` when the connection was cut; an error ends this listener too.
                    while let Ok(Some(n)) = l.try_recv().await {
                        on(Some(n.payload()));
                        wake.notify_one();
                    }
                    on(None);
                    wake.notify_one();
                }
                tokio::time::sleep(retry).await;
            }
        });
        Self { notify, task }
    }

    /// Resolves at the next wake-up; one pending permit covers every notification before it.
    pub async fn notified(&self) {
        self.notify.notified().await;
    }
}

async fn open(pool: &PgPool, channel: &str) -> Option<PgListener> {
    let mut l = PgListener::connect_with(pool).await.ok()?;
    l.listen(channel).await.ok()?;
    Some(l)
}

impl Drop for Wakes {
    fn drop(&mut self) {
        self.task.abort();
    }
}
