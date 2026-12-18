// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The reconcile loop. Watch events of this install's objects and Pods only **name** what to pass (a Pod has its
//! object's name); each pass reads from the API server. Every [`RESYNC`] all objects are passed again, so a lost
//! event costs one period. Passes run one at a time: one object never has two passes.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

use futures_util::stream::{self, StreamExt};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use krishiv_platform_compute_kubernetes::crd::INSTALL_LABEL;
use kube::api::ListParams;
use kube::runtime::{WatchStreamExt, watcher};
use tokio::time::{Duration, Instant};

use crate::cluster::Cluster;
use crate::config::OperatorConfig;
use crate::kube_cluster::KubeCluster;
use crate::pass::{self, Next};

/// How often every object is passed again without an event.
pub const RESYNC: Duration = Duration::from_secs(30);
/// The wait before a pass that asked to come back, or that failed.
pub const RETRY: Duration = Duration::from_secs(2);

/// The names waiting for a pass: now, first come first, or from a time on.
#[derive(Debug, Default)]
struct Queue {
    now: VecDeque<String>,
    /// The names in `now`.
    queued: BTreeSet<String>,
    later: BTreeMap<String, Instant>,
}

impl Queue {
    fn add(&mut self, name: String) {
        self.later.remove(&name);
        if self.queued.insert(name.clone()) {
            self.now.push_back(name);
        }
    }

    fn retry(&mut self, name: String, at: Instant) {
        if !self.queued.contains(&name) {
            self.later.insert(name, at);
        }
    }

    fn take(&mut self, now: Instant) -> Option<String> {
        let mut due: Vec<(Instant, String)> = self
            .later
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(name, at)| (*at, name.clone()))
            .collect();
        due.sort();
        for (_, name) in due {
            self.add(name);
        }
        let name = self.now.pop_front()?;
        self.queued.remove(&name);
        Some(name)
    }

    fn next_due(&self) -> Option<Instant> {
        self.later.values().min().copied()
    }
}

/// Runs the loop until `stop` is ready. A pass under way is finished first.
pub async fn run(cluster: KubeCluster, config: &OperatorConfig, stop: impl Future<Output = ()>) {
    let selector = format!("{INSTALL_LABEL}={}", config.install_id());
    let watch = watcher::Config::default().labels(&selector);
    let objects = watcher(cluster.objects.clone(), watch.clone())
        .default_backoff()
        .touched_objects()
        .map(|o| o.map(|o| o.metadata.name).map_err(|e| e.to_string()));
    let pods = watcher(cluster.pods.clone(), watch)
        .default_backoff()
        .touched_objects()
        .map(|p| p.map(|p| p.metadata.name).map_err(|e| e.to_string()));
    let mut events = std::pin::pin!(stream::select(objects, pods));
    let mut stop = std::pin::pin!(stop);
    let mut resync = tokio::time::interval(RESYNC);
    resync.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut queue = Queue::default();
    let mut looked = HashSet::new();
    let list = ListParams::default().labels(&selector);
    loop {
        let due = queue.next_due();
        // Stop, events and the resync are looked at before the next pass, so a busy queue starves none of them.
        tokio::select! {
            biased;
            () = &mut stop => return,
            _ = resync.tick() => match cluster.list(&list).await {
                Ok(objects) => {
                    // A deleted object's missing settings are forgotten with it.
                    let uids: HashSet<&String> =
                        objects.items.iter().filter_map(|o| o.metadata.uid.as_ref()).collect();
                    looked.retain(|uid| uids.contains(uid));
                    for name in objects.into_iter().filter_map(|o| o.metadata.name) {
                        queue.add(name);
                    }
                }
                Err(e) => eprintln!("krishiv-operator: list: {e}"),
            },
            Some(event) = events.next() => match event {
                Ok(Some(name)) => queue.add(name),
                Ok(None) => {}
                Err(e) => eprintln!("krishiv-operator: watch: {e}"),
            },
            () = tokio::time::sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() && queue.now.is_empty() => {}
            () = std::future::ready(()), if !queue.now.is_empty() => {}
        }
        let Some(name) = queue.take(Instant::now()) else {
            continue;
        };
        match one(&cluster, &name, config, &mut looked).await {
            Ok(Next::Later) => {}
            Ok(Next::Soon) => queue.retry(name, Instant::now() + RETRY),
            Err(e) => {
                eprintln!("krishiv-operator: {name}: {e}");
                queue.retry(name, Instant::now() + RETRY);
            }
        }
    }
}

async fn one(
    cluster: &KubeCluster,
    name: &str,
    config: &OperatorConfig,
    looked: &mut HashSet<String>,
) -> Result<Next, pass::PassError> {
    let Some(object) = cluster.object(name).await? else {
        return Ok(Next::Later);
    };
    let now = Time(k8s_openapi::jiff::Timestamp::now());
    match pass::run(cluster, &object, config, looked, &now).await {
        // It will not decode until it is written again, which is an event: no retry.
        Err(pass::PassError::Decode(e)) => {
            eprintln!("krishiv-operator: {name}: not a KrishivCompute: {e}");
            Ok(Next::Later)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retry_waits_and_an_event_overtakes_it() {
        let start = Instant::now();
        let mut queue = Queue::default();
        queue.retry("a".to_owned(), start + RETRY);
        assert_eq!(queue.take(start), None);
        assert_eq!(queue.next_due(), Some(start + RETRY));
        queue.add("a".to_owned());
        assert_eq!(queue.take(start).as_deref(), Some("a"));
        assert_eq!(queue.next_due(), None);
        queue.retry("b".to_owned(), start + RETRY);
        assert_eq!(queue.take(start + RETRY).as_deref(), Some("b"));
    }

    #[test]
    fn names_are_passed_in_the_order_they_came_once_each() {
        let now = Instant::now();
        let mut queue = Queue::default();
        for name in ["b", "a", "b"] {
            queue.add(name.to_owned());
        }
        assert_eq!(queue.take(now).as_deref(), Some("b"));
        queue.add("b".to_owned());
        assert_eq!(queue.take(now).as_deref(), Some("a"));
        assert_eq!(queue.take(now).as_deref(), Some("b"));
        assert_eq!(queue.take(now), None);
    }
}
