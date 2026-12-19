// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sandbox metrics: how many sandboxes are active, how long a start takes, why sandboxes stop, and what the
//! sweep found that no row names.

use std::collections::BTreeMap;
use std::sync::PoisonError;
use std::time::Duration;

use super::{
    Distribution, Label, MetricDef, MetricKind, Metrics, header, histogram, label_text, line,
};

/// Sandboxes as they are now.
pub static SANDBOX_ACTIVE: MetricDef = MetricDef {
    name: "krishiv_platform_sandbox_active_sandboxes",
    kind: MetricKind::Gauge,
    labels: &[Label::Profile, Label::Backend],
    help: "Sandboxes that are starting, running or stopping, by profile (`session`, `task`) and backend. Counted \
           from the database on every sweep, so every server shows the same number: take the maximum, not the sum.",
};

/// How long a start takes.
pub static SANDBOX_START_DURATION: MetricDef = MetricDef {
    name: "krishiv_platform_sandbox_start_duration_seconds",
    kind: MetricKind::Histogram,
    labels: &[Label::Profile, Label::Path],
    help: "Seconds from the request for a sandbox to its being ready for commands. `path` is `cold` when the \
           sandbox was made for the request. A sandbox that never got ready is not in it.",
};

/// Why sandboxes stop.
pub static SANDBOX_STOPS: MetricDef = MetricDef {
    name: "krishiv_platform_sandbox_stops_total",
    kind: MetricKind::Counter,
    labels: &[Label::Reason],
    help: "Sandboxes destroyed, by why they stopped (`idle`, `lifetime`, `deadline`, `lease`, `owner`, `admin`, \
           `backend_lost`; `failed` for one that did not start or broke, `ended` for one whose code ended by itself).",
};

/// What the sweep destroyed that no row names.
pub static SANDBOX_ORPHANS: MetricDef = MetricDef {
    name: "krishiv_platform_sandbox_orphans_total",
    kind: MetricKind::Counter,
    labels: &[],
    help: "Sandboxes the sweep found on a backend with no row of their own, and destroyed. Above 0, something \
           made a sandbox and lost it: look at the log line of the sweep.",
};

/// The sandbox series.
#[derive(Debug, Clone, Default)]
pub(super) struct Sandboxes {
    active: BTreeMap<(&'static str, &'static str), u64>,
    starts: BTreeMap<(&'static str, &'static str), Distribution>,
    stops: BTreeMap<&'static str, u64>,
    /// `None` until the first sweep: a server that never swept says nothing, one that did shows its 0.
    orphans: Option<u64>,
}

impl Metrics {
    /// Sets how many sandboxes are active, by profile and backend. A pair that was there before and is not now
    /// becomes 0, so its series does not end at its last number.
    pub fn sandboxes_active(&self, counts: &[(&'static str, &'static str, u64)]) {
        let mut sandboxes = self.sandboxes();
        for count in sandboxes.active.values_mut() {
            *count = 0;
        }
        for (profile, backend, count) in counts {
            *sandboxes.active.entry((profile, backend)).or_default() += count;
        }
    }

    /// Counts one sandbox that got ready: its profile, `cold` or `warm`, and how long after the request.
    pub fn sandbox_started(&self, profile: &'static str, path: &'static str, took: Duration) {
        self.sandboxes()
            .starts
            .entry((profile, path))
            .or_default()
            .observe(took);
    }

    /// Counts one destroyed sandbox, by why it stopped.
    pub fn sandbox_stopped(&self, reason: &'static str) {
        *self.sandboxes().stops.entry(reason).or_default() += 1;
    }

    /// Counts what one sweep destroyed that no row names; 0 is worth a call, so that the series exists.
    pub fn sandbox_orphans(&self, found: u64) {
        *self.sandboxes().orphans.get_or_insert(0) += found;
    }

    fn sandboxes(&self) -> std::sync::MutexGuard<'_, Sandboxes> {
        self.sandboxes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The text of the sandbox metrics that have a series.
    pub(super) fn render_sandboxes(&self, out: &mut String) {
        let sandboxes = self.sandboxes().clone();
        if !sandboxes.active.is_empty() {
            let def = &SANDBOX_ACTIVE;
            header(out, def);
            for ((profile, backend), count) in &sandboxes.active {
                let labels = label_text(def.labels, &[profile, backend]);
                line(out, def.name, &labels, &count.to_string());
            }
        }
        if !sandboxes.starts.is_empty() {
            let def = &SANDBOX_START_DURATION;
            header(out, def);
            for ((profile, path), series) in &sandboxes.starts {
                histogram(
                    out,
                    def.name,
                    &label_text(def.labels, &[profile, path]),
                    series,
                );
            }
        }
        if !sandboxes.stops.is_empty() {
            let def = &SANDBOX_STOPS;
            header(out, def);
            for (reason, count) in &sandboxes.stops {
                let labels = label_text(def.labels, &[reason]);
                line(out, def.name, &labels, &count.to_string());
            }
        }
        if let Some(count) = sandboxes.orphans {
            let def = &SANDBOX_ORPHANS;
            header(out, def);
            out.push_str(def.name);
            out.push_str(&format!(" {count}\n"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sandbox_series_render() {
        let metrics = Metrics::new();
        metrics.sandboxes_active(&[("session", "docker", 3), ("task", "docker", 1)]);
        metrics.sandbox_started("session", "cold", Duration::from_millis(1500));
        metrics.sandbox_stopped("idle");
        metrics.sandbox_stopped("idle");
        metrics.sandbox_orphans(0);
        let text = metrics.render();
        let start = "krishiv_platform_sandbox_start_duration_seconds";
        let series = "profile=\"session\",path=\"cold\"";
        for want in [
            "krishiv_platform_sandbox_active_sandboxes{profile=\"session\",backend=\"docker\"} 3"
                .to_owned(),
            "krishiv_platform_sandbox_active_sandboxes{profile=\"task\",backend=\"docker\"} 1"
                .to_owned(),
            format!("{start}_bucket{{{series},le=\"1\"}} 0"),
            format!("{start}_bucket{{{series},le=\"2.5\"}} 1"),
            format!("{start}_count{{{series}}} 1"),
            "krishiv_platform_sandbox_stops_total{reason=\"idle\"} 2".to_owned(),
            "krishiv_platform_sandbox_orphans_total 0".to_owned(),
        ] {
            assert!(text.lines().any(|line| line == want), "{want} in {text}");
        }
    }

    /// A gauge whose last sandbox ended shows 0, not the last number it had.
    #[test]
    fn a_pair_that_is_gone_becomes_zero() {
        let metrics = Metrics::new();
        metrics.sandboxes_active(&[("session", "docker", 3)]);
        metrics.sandboxes_active(&[]);
        let want =
            "krishiv_platform_sandbox_active_sandboxes{profile=\"session\",backend=\"docker\"} 0";
        assert!(metrics.render().lines().any(|line| line == want));
    }

    #[test]
    fn orphans_add_up_over_the_sweeps() {
        let metrics = Metrics::new();
        for found in [0, 2, 1] {
            metrics.sandbox_orphans(found);
        }
        assert!(
            metrics
                .render()
                .ends_with("krishiv_platform_sandbox_orphans_total 3\n")
        );
    }
}
