// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The platform's metrics, built like the engine's (`krishiv-exec` `metrics`): every metric is a
//! [`MetricDef`] of [`CATALOGUE`], the registry is an object a program holds and never a global, and the
//! Prometheus text is written by hand.
//!
//! **Names** are `krishiv_platform_<module>_<what>_<unit>`, in base units, a counter's ending in `_total`.
//! **Labels** are the variants of [`Label`] and no others. A label's value is a `&'static str`, so a customer's
//! name, a path or a statement cannot become one, except `route`: a `&str` kept as a `String`, which is safe because
//! the frame takes it from the route table's matched template (the router's layer writes it first), never from the
//! request's path. The organization and the workspace are not labels of the request metrics.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// The content type of [`Metrics::render`]'s text: Prometheus text exposition 0.0.4.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// The upper bounds of every duration histogram, in seconds (the engine's).
pub const BUCKETS: &[f64] = &[
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 300.0,
];

/// What a metric measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    /// A sum that only grows.
    Counter,
    /// A distribution over [`BUCKETS`].
    Histogram,
    /// A value as it is now.
    Gauge,
}

impl MetricKind {
    /// `counter`, `histogram` or `gauge`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::Histogram => "histogram",
            Self::Gauge => "gauge",
        }
    }
}

/// The closed list of labels. A new one changes that list first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Label {
    /// A route's template, as the route table writes it.
    Route,
    /// The HTTP method.
    Method,
    /// The class of a status (`2xx`).
    StatusClass,
    /// The API's error code.
    Code,
    /// A role.
    Role,
    /// A backend.
    Backend,
    /// How something ended.
    Result,
}

impl Label {
    /// The label's name in the text.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Route => "route",
            Self::Method => "method",
            Self::StatusClass => "status_class",
            Self::Code => "code",
            Self::Role => "role",
            Self::Backend => "backend",
            Self::Result => "result",
        }
    }
}

/// One metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetricDef {
    /// The name, as Prometheus shows it.
    pub name: &'static str,
    /// What it measures.
    pub kind: MetricKind,
    /// Its labels, in the order a series is keyed.
    pub labels: &'static [Label],
    /// One line for the reader.
    pub help: &'static str,
}

/// The labels of the request metrics.
const REQUEST_LABELS: &[Label] = &[Label::Route, Label::Method, Label::Code];

/// Requests answered.
pub static HTTP_REQUESTS: MetricDef = MetricDef {
    name: "krishiv_platform_http_requests_total",
    kind: MetricKind::Counter,
    labels: REQUEST_LABELS,
    help: "Requests answered. `route` is the route's template (under a protocol root such as `/iceberg`, the \
           protocol router's template), `unmatched` when the request reached no route (an unknown path, or an \
           answer given before routing); `code` is the error code answered, `ok` when the answer is no error. A \
           protocol's own error answer (the Iceberg REST catalog's) keeps its body, and `code` is the platform \
           code of its status, not the code in that body.",
};

/// How long requests took.
pub static HTTP_REQUEST_DURATION: MetricDef = MetricDef {
    name: "krishiv_platform_http_request_duration_seconds",
    kind: MetricKind::Histogram,
    labels: REQUEST_LABELS,
    help: "Seconds from a request's arrival to its answer. Labels as for the requests counted.",
};

/// Failed runs of the install authority's renewal.
pub static INSTALL_AUTHORITY_RENEWAL_FAILURES: MetricDef = MetricDef {
    name: "krishiv_platform_install_authority_renewal_failures_total",
    kind: MetricKind::Counter,
    labels: &[Label::Result],
    help: "Runs of the install authority's renewal that failed; `result` is why (`lock_timeout`, `io`, \
           `unreadable`, `missing`, `mismatch`, `expired`, `not_yet_valid`, `clock`: this machine's clock is over an \
           hour from the database's, `build`, `store`, `record`: renewed, only its record is not written, \
           `internal`). Everything works until the issuing certificates end.",
};

/// When the install authority's issuing certificates end.
pub static INSTALL_AUTHORITY_NOT_AFTER: MetricDef = MetricDef {
    name: "krishiv_platform_install_authority_issuers_not_after_seconds",
    kind: MetricKind::Gauge,
    labels: &[],
    help: "When the first of the install authority's certificates this process holds ends, in seconds since the \
           epoch. Renewal starts 30 days before; past it no compute member starts.",
};

/// Engine sessions ended because their agent is suspended.
pub static AGENT_SESSIONS_ENDED: MetricDef = MetricDef {
    name: "krishiv_platform_agents_sessions_ended_after_suspend_total",
    kind: MetricKind::Counter,
    labels: &[],
    help: "Engine sessions the platform ended because the agent they ran as, or for, is suspended or removed. \
           Sessions opened with a token from before the suspension; such tokens last 15 minutes at most.",
};

/// Every metric, in the order the text and the reference show them.
pub static CATALOGUE: &[&MetricDef] = &[
    &HTTP_REQUESTS,
    &HTTP_REQUEST_DURATION,
    &INSTALL_AUTHORITY_RENEWAL_FAILURES,
    &INSTALL_AUTHORITY_NOT_AFTER,
    &AGENT_SESSIONS_ENDED,
];

/// The method and the code of a series, under its route template (a matched path the router names, so never a
/// path with ids): the values of [`REQUEST_LABELS`].
type MethodCode = (&'static str, &'static str);

/// One series of a histogram.
#[derive(Debug, Clone, Default)]
struct Distribution {
    /// `buckets[i]` counts the observations in `(BUCKETS[i-1], BUCKETS[i]]`.
    buckets: [u64; BUCKETS.len()],
    count: u64,
    sum: f64,
}

/// The series of the request metrics: the counter is the histogram's count, so the two never disagree.
/// By route first, so a request of a known route allocates nothing.
type Requests = BTreeMap<String, BTreeMap<MethodCode, Distribution>>;

/// A program's metrics.
#[derive(Debug, Default)]
pub struct Metrics {
    requests: Mutex<Requests>,
    authority: Mutex<InstallAuthority>,
    agent_sessions_ended: AtomicU64,
}

/// The install authority's series.
#[derive(Debug, Clone, Default)]
struct InstallAuthority {
    failures: BTreeMap<&'static str, u64>,
    not_after: Option<u64>,
}

impl Metrics {
    /// Metrics with nothing counted.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn requests(&self) -> MutexGuard<'_, Requests> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn authority(&self) -> MutexGuard<'_, InstallAuthority> {
        self.authority
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a failed renewal of the install authority, by why it failed.
    pub fn install_authority_renewal_failed(&self, result: &'static str) {
        *self.authority().failures.entry(result).or_default() += 1;
    }

    /// Sets when the install authority's certificates end, in seconds since the epoch.
    pub fn install_authority_not_after(&self, unix_seconds: u64) {
        self.authority().not_after = Some(unix_seconds);
    }

    /// Counts engine sessions ended because their agent is suspended.
    pub fn agent_sessions_ended(&self, sessions: u64) {
        self.agent_sessions_ended
            .fetch_add(sessions, Ordering::Relaxed);
    }

    /// Counts one answered request: its route template, method and code, and how long it took.
    pub fn http_request(
        &self,
        route: &str,
        method: &'static str,
        code: &'static str,
        took: Duration,
    ) {
        let seconds = took.as_secs_f64();
        let mut requests = self.requests();
        let by_route = match requests.get_mut(route) {
            Some(by_route) => by_route,
            None => requests.entry(route.to_owned()).or_default(),
        };
        let series = by_route.entry((method, code)).or_default();
        if let Some(bucket) = BUCKETS.iter().position(|bound| seconds <= *bound) {
            series.buckets[bucket] += 1;
        }
        series.count += 1;
        series.sum += seconds;
    }

    /// The Prometheus text of every metric that has a series.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        self.render_requests(&mut out);
        let authority = self.authority().clone();
        if !authority.failures.is_empty() {
            let def = &INSTALL_AUTHORITY_RENEWAL_FAILURES;
            header(&mut out, def);
            for (result, count) in &authority.failures {
                let labels = label_text(def.labels, &[result]);
                line(&mut out, def.name, &labels, &count.to_string());
            }
        }
        if let Some(end) = authority.not_after {
            let def = &INSTALL_AUTHORITY_NOT_AFTER;
            header(&mut out, def);
            let _ = writeln!(out, "{} {end}", def.name);
        }
        let ended = self.agent_sessions_ended.load(Ordering::Relaxed);
        if ended > 0 {
            let def = &AGENT_SESSIONS_ENDED;
            header(&mut out, def);
            let _ = writeln!(out, "{} {ended}", def.name);
        }
        out
    }

    fn render_requests(&self, out: &mut String) {
        let requests = self.requests().clone();
        if requests.is_empty() {
            return;
        }
        header(out, &HTTP_REQUESTS);
        let series_of = || {
            requests.iter().flat_map(|(route, by_route)| {
                by_route
                    .iter()
                    .map(move |((method, code), series)| ([route.as_str(), method, code], series))
            })
        };
        for (key, series) in series_of() {
            let labels = label_text(HTTP_REQUESTS.labels, &key);
            line(out, HTTP_REQUESTS.name, &labels, &series.count.to_string());
        }
        let name = HTTP_REQUEST_DURATION.name;
        header(out, &HTTP_REQUEST_DURATION);
        for (key, series) in series_of() {
            let labels = label_text(HTTP_REQUEST_DURATION.labels, &key);
            let bucket = format!("{name}_bucket");
            let mut below = 0;
            for (bound, count) in BUCKETS.iter().zip(series.buckets) {
                below += count;
                let with_bound = format!("{labels},le=\"{bound}\"");
                line(out, &bucket, &with_bound, &below.to_string());
            }
            let all = format!("{labels},le=\"+Inf\"");
            line(out, &bucket, &all, &series.count.to_string());
            line(
                out,
                &format!("{name}_sum"),
                &labels,
                &series.sum.to_string(),
            );
            line(
                out,
                &format!("{name}_count"),
                &labels,
                &series.count.to_string(),
            );
        }
    }
}

/// The `# HELP` and `# TYPE` lines.
fn header(out: &mut String, def: &MetricDef) {
    let help = def.help.replace('\\', "\\\\").replace('\n', "\\n");
    // Writing into a `String` cannot fail.
    let _ = writeln!(out, "# HELP {} {help}", def.name);
    let _ = writeln!(out, "# TYPE {} {}", def.name, def.kind.as_str());
}

/// `route="…",method="…"`.
fn label_text(labels: &[Label], values: &[&str]) -> String {
    labels
        .iter()
        .zip(values)
        .map(|(label, value)| format!("{}=\"{}\"", label.name(), escaped(value)))
        .collect::<Vec<_>>()
        .join(",")
}

/// A label value as the text writes it.
fn escaped(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// One sample line.
fn line(out: &mut String, name: &str, labels: &str, value: &str) {
    let _ = writeln!(out, "{name}{{{labels}}} {value}");
}

/// The metrics reference (`docs/reference/platform-metrics.md`), written from [`CATALOGUE`].
#[must_use]
pub fn reference() -> String {
    let mut out = String::from(
        "# Platform metrics\n\n\
         Written from the registry in `crates/krishiv-platform-telemetry`; do not edit by hand. `platformd` \
         serves them\nin Prometheus text at `GET /metrics` on its ops listener; `krishiv-router` has no ops listener and serves \
         none.\nA request whose client goes away before the answer is not counted, nor one the forwarded-address rule refuses\n\
         (`krishiv_platform_api::forwarded`: it answers before the frame).\n\n\
         | Metric | Kind | Labels | What it measures |\n|---|---|---|---|\n",
    );
    for def in CATALOGUE {
        let labels: Vec<&str> = def.labels.iter().map(|label| label.name()).collect();
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} |",
            def.name,
            def.kind.as_str(),
            labels.join(", "),
            def.help
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_rule() {
        for (i, def) in CATALOGUE.iter().enumerate() {
            let rest = def.name.strip_prefix("krishiv_platform_");
            assert!(
                rest.is_some_and(|rest| rest.split('_').count() >= 3),
                "{}: krishiv_platform_<module>_<what>_<unit>",
                def.name
            );
            assert!(
                def.name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{}",
                def.name
            );
            let unit = match def.kind {
                MetricKind::Counter => "_total",
                MetricKind::Histogram | MetricKind::Gauge => "_seconds",
            };
            assert!(def.name.ends_with(unit), "{}", def.name);
            assert!(
                !def.help.is_empty() && !def.help.contains('|'),
                "{}",
                def.name
            );
            assert!(
                CATALOGUE.iter().skip(i + 1).all(|o| o.name != def.name),
                "{} twice",
                def.name
            );
        }
    }

    #[test]
    fn the_request_metrics_have_no_tenant_label() {
        assert_eq!(
            HTTP_REQUESTS
                .labels
                .iter()
                .map(|l| l.name())
                .collect::<Vec<_>>(),
            ["route", "method", "code"]
        );
        assert_eq!(HTTP_REQUESTS.labels, HTTP_REQUEST_DURATION.labels);
    }

    #[test]
    fn every_label_has_its_name_of_the_closed_list() {
        let names = [
            Label::Route,
            Label::Method,
            Label::StatusClass,
            Label::Code,
            Label::Role,
            Label::Backend,
            Label::Result,
        ]
        .map(Label::name);
        assert_eq!(
            names,
            [
                "route",
                "method",
                "status_class",
                "code",
                "role",
                "backend",
                "result"
            ]
        );
    }

    #[test]
    fn nothing_counted_renders_nothing() {
        assert_eq!(Metrics::new().render(), "");
    }

    #[test]
    fn the_text_has_cumulative_buckets_count_and_sum() {
        let metrics = Metrics::new();
        let route = "/api/v1/version";
        metrics.http_request(route, "GET", "ok", Duration::from_millis(1));
        metrics.http_request(route, "GET", "ok", Duration::from_millis(250));
        // Past the last bound: only `+Inf` counts it.
        metrics.http_request(route, "GET", "ok", Duration::from_secs(400));
        metrics.http_request("unmatched", "other", "not_found", Duration::ZERO);
        let text = metrics.render();
        let series = "route=\"/api/v1/version\",method=\"GET\",code=\"ok\"";
        let name = "krishiv_platform_http_request_duration_seconds";
        for wanted in [
            "# TYPE krishiv_platform_http_requests_total counter".to_owned(),
            format!("# TYPE {name} histogram"),
            format!("krishiv_platform_http_requests_total{{{series}}} 3"),
            "krishiv_platform_http_requests_total{route=\"unmatched\",method=\"other\",\
             code=\"not_found\"} 1"
                .to_owned(),
            format!("{name}_bucket{{{series},le=\"0.001\"}} 1"),
            format!("{name}_bucket{{{series},le=\"0.1\"}} 1"),
            format!("{name}_bucket{{{series},le=\"0.25\"}} 2"),
            format!("{name}_bucket{{{series},le=\"300\"}} 2"),
            format!("{name}_bucket{{{series},le=\"+Inf\"}} 3"),
            format!("{name}_count{{{series}}} 3"),
            format!("{name}_sum{{{series}}} 400.251"),
        ] {
            assert!(text.lines().any(|l| l == wanted), "{wanted}\n{text}");
        }
        assert_eq!(text.matches("# HELP ").count(), 2, "{text}");
    }

    #[test]
    fn a_label_value_is_escaped() {
        let metrics = Metrics::new();
        metrics.http_request("a\\b\"c\nd", "GET", "ok", Duration::ZERO);
        assert!(
            metrics.render().contains("route=\"a\\\\b\\\"c\\nd\""),
            "{}",
            metrics.render()
        );
    }

    #[test]
    fn the_install_authority_series_render_without_any_request() {
        let metrics = Metrics::new();
        assert_eq!(metrics.render(), "");
        metrics.install_authority_not_after(1_800_000_000);
        metrics.install_authority_renewal_failed("io");
        metrics.install_authority_renewal_failed("io");
        let text = metrics.render();
        for want in [
            "# TYPE krishiv_platform_install_authority_renewal_failures_total counter",
            "krishiv_platform_install_authority_renewal_failures_total{result=\"io\"} 2",
            "# TYPE krishiv_platform_install_authority_issuers_not_after_seconds gauge",
            "krishiv_platform_install_authority_issuers_not_after_seconds 1800000000",
        ] {
            assert!(text.lines().any(|line| line == want), "{want} in {text}");
        }
    }

    #[test]
    fn the_ended_agent_sessions_render_once_one_was_ended() {
        let metrics = Metrics::new();
        metrics.agent_sessions_ended(0);
        assert_eq!(metrics.render(), "");
        metrics.agent_sessions_ended(2);
        metrics.agent_sessions_ended(1);
        let text = metrics.render();
        for want in [
            "# TYPE krishiv_platform_agents_sessions_ended_after_suspend_total counter",
            "krishiv_platform_agents_sessions_ended_after_suspend_total 3",
        ] {
            assert!(text.lines().any(|line| line == want), "{want} in {text}");
        }
    }
}
