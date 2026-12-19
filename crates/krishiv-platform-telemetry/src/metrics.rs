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
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// The content type of [`Metrics::render`]'s text: Prometheus text exposition 0.0.4.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// The upper bounds of a duration histogram, in seconds (the engine's).
pub const BUCKETS: &[f64] = &[
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 300.0,
];

/// The upper bounds of how long a job's run took, in seconds: a run may take hours.
pub const RUN_BUCKETS: &[f64] = &[
    1.0, 5.0, 10.0, 30.0, 60.0, 300.0, 600.0, 1800.0, 3600.0, 7200.0, 14400.0, 43200.0, 86400.0,
];

/// What a metric measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    /// A sum that only grows.
    Counter,
    /// A distribution over [`BUCKETS`] or [`RUN_BUCKETS`].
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
    /// The state a run ended in.
    State,
    /// The kind of trigger that started a run.
    Trigger,
    /// Why a run waits.
    Reason,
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
            Self::State => "state",
            Self::Trigger => "trigger",
            Self::Reason => "reason",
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

/// Job runs that ended.
pub static JOBS_RUNS: MetricDef = MetricDef {
    name: "krishiv_platform_jobs_runs_total",
    kind: MetricKind::Counter,
    labels: &[Label::State, Label::Trigger],
    help: "Job runs that ended, by their last `state` (`succeeded`, `failed`, `cancelled`, `timed_out`, or \
           `skipped` for a fire that started nothing) and the kind of `trigger` that started them. Counted by the copy \
           that wrote the end.",
};

/// How long job runs took.
pub static JOBS_RUN_DURATION: MetricDef = MetricDef {
    name: "krishiv_platform_jobs_run_duration_seconds",
    kind: MetricKind::Histogram,
    labels: &[],
    help: "Seconds from the start of a job run's first attempt to the run's end. A run that never started is not in it.",
};

/// How long attempts waited for their start.
pub static JOBS_DISPATCH_LATENCY: MetricDef = MetricDef {
    name: "krishiv_platform_jobs_dispatch_latency_seconds",
    kind: MetricKind::Histogram,
    labels: &[],
    help: "Seconds from the time a task attempt was due (a schedule's fire time, the end of the tasks before it, or \
           the end of a retry's backoff) to its start. Every wait is in it: the overlap policy's, a cap's, a machine's.",
};

/// Runs that wait.
pub static JOBS_WAITING: MetricDef = MetricDef {
    name: "krishiv_platform_jobs_waiting_runs",
    kind: MetricKind::Gauge,
    labels: &[Label::Reason],
    help: "Job runs that have not started and wait, by `reason`. Every copy that runs the scheduler reports the \
           whole install's number: take one copy's, not the sum.",
};

/// How far the event triggers are behind.
pub static JOBS_TRIGGER_LAG: MetricDef = MetricDef {
    name: "krishiv_platform_jobs_trigger_lag_seconds",
    kind: MetricKind::Gauge,
    labels: &[],
    help: "Seconds since the oldest event that a job's event trigger has still to read; 0 when every one is read. Every \
           copy that runs the scheduler reports the whole install's number: take one copy's, not the sum.",
};

/// Leases a copy lost.
pub static JOBS_LEASES_LOST: MetricDef = MetricDef {
    name: "krishiv_platform_jobs_leases_lost_total",
    kind: MetricKind::Counter,
    labels: &[],
    help: "Task attempts this copy had to let go: it could not renew the lease in time, or found the attempt ended \
           or held by another copy.",
};

/// Leases a copy took over.
pub static JOBS_LEASES_TAKEN_OVER: MetricDef = MetricDef {
    name: "krishiv_platform_jobs_leases_taken_over_total",
    kind: MetricKind::Counter,
    labels: &[],
    help: "Task attempts this copy took over after their lease lapsed, those a stopped copy gave back among them.",
};

/// Every metric, in the order the text and the reference show them.
pub static CATALOGUE: &[&MetricDef] = &[
    &HTTP_REQUESTS,
    &HTTP_REQUEST_DURATION,
    &INSTALL_AUTHORITY_RENEWAL_FAILURES,
    &INSTALL_AUTHORITY_NOT_AFTER,
    &JOBS_RUNS,
    &JOBS_RUN_DURATION,
    &JOBS_DISPATCH_LATENCY,
    &JOBS_WAITING,
    &JOBS_TRIGGER_LAG,
    &JOBS_LEASES_LOST,
    &JOBS_LEASES_TAKEN_OVER,
];

/// The method and the code of a series, under its route template (a matched path the router names, so never a
/// path with ids): the values of [`REQUEST_LABELS`].
type MethodCode = (&'static str, &'static str);

/// One series of a histogram.
#[derive(Debug, Clone)]
struct Distribution {
    /// The upper bounds of `buckets`.
    bounds: &'static [f64],
    /// `buckets[i]` counts the observations in `(bounds[i-1], bounds[i]]`.
    buckets: Vec<u64>,
    count: u64,
    sum: f64,
}

impl Distribution {
    fn new(bounds: &'static [f64]) -> Self {
        Self {
            bounds,
            buckets: vec![0; bounds.len()],
            count: 0,
            sum: 0.0,
        }
    }

    fn observe(&mut self, seconds: f64) {
        let bucket = self.bounds.iter().position(|bound| seconds <= *bound);
        if let Some(count) = bucket.and_then(|i| self.buckets.get_mut(i)) {
            *count += 1;
        }
        self.count += 1;
        self.sum += seconds;
    }
}

/// The series of the request metrics: the counter is the histogram's count, so the two never disagree.
/// By route first, so a request of a known route allocates nothing.
type Requests = BTreeMap<String, BTreeMap<MethodCode, Distribution>>;

/// The series of the jobs metrics.
#[derive(Debug, Clone)]
struct JobSeries {
    /// By state and trigger.
    runs: BTreeMap<(&'static str, &'static str), u64>,
    run_duration: Distribution,
    dispatch_latency: Distribution,
    /// By reason; empty until the scheduler runs here.
    waiting: BTreeMap<&'static str, u64>,
    trigger_lag: Option<Duration>,
    leases_lost: u64,
    leases_taken_over: u64,
}

impl Default for JobSeries {
    fn default() -> Self {
        Self {
            runs: BTreeMap::new(),
            run_duration: Distribution::new(RUN_BUCKETS),
            dispatch_latency: Distribution::new(BUCKETS),
            waiting: BTreeMap::new(),
            trigger_lag: None,
            leases_lost: 0,
            leases_taken_over: 0,
        }
    }
}

/// A program's metrics.
#[derive(Debug, Default)]
pub struct Metrics {
    requests: Mutex<Requests>,
    authority: Mutex<InstallAuthority>,
    jobs: Mutex<JobSeries>,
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

    /// Counts one answered request: its route template, method and code, and how long it took.
    pub fn http_request(
        &self,
        route: &str,
        method: &'static str,
        code: &'static str,
        took: Duration,
    ) {
        let mut requests = self.requests();
        let by_route = match requests.get_mut(route) {
            Some(by_route) => by_route,
            None => requests.entry(route.to_owned()).or_default(),
        };
        by_route
            .entry((method, code))
            .or_insert_with(|| Distribution::new(BUCKETS))
            .observe(took.as_secs_f64());
    }

    fn jobs(&self) -> MutexGuard<'_, JobSeries> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a job run that ended in `state`, with the time since its start when it had started.
    pub fn job_run_ended(&self, state: &'static str, trigger: &'static str, ran: Option<Duration>) {
        let mut jobs = self.jobs();
        *jobs.runs.entry((state, trigger)).or_default() += 1;
        if let Some(ran) = ran {
            jobs.run_duration.observe(ran.as_secs_f64());
        }
    }

    /// Counts a task attempt that started `waited` after it was due.
    pub fn job_attempt_started(&self, waited: Duration) {
        self.jobs().dispatch_latency.observe(waited.as_secs_f64());
    }

    /// Sets how many job runs wait for each reason; a reason not in `by_reason` has no number any more.
    pub fn job_runs_waiting(&self, by_reason: impl IntoIterator<Item = (&'static str, u64)>) {
        let waiting = by_reason.into_iter().collect();
        self.jobs().waiting = waiting;
    }

    /// Sets how long the oldest event a job trigger has still to read has waited.
    pub fn job_trigger_lag(&self, behind: Duration) {
        self.jobs().trigger_lag = Some(behind);
    }

    /// Counts a task attempt this program had to let go.
    pub fn job_lease_lost(&self) {
        self.jobs().leases_lost += 1;
    }

    /// Counts `n` task attempts this program took over.
    pub fn job_leases_taken_over(&self, n: usize) {
        self.jobs().leases_taken_over += u64::try_from(n).unwrap_or(u64::MAX);
    }

    /// The Prometheus text of every metric that has a series.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        // Copies, so nothing that counts waits for the text.
        let requests = self.requests().clone();
        render_requests(&mut out, &requests);
        let authority = self.authority().clone();
        if !authority.failures.is_empty() {
            let def = &INSTALL_AUTHORITY_RENEWAL_FAILURES;
            header(&mut out, def);
            for (result, count) in &authority.failures {
                let labels = label_text(def.labels, &[result]);
                number(&mut out, def.name, &labels, *count);
            }
        }
        if let Some(end) = authority.not_after {
            let def = &INSTALL_AUTHORITY_NOT_AFTER;
            header(&mut out, def);
            let _ = writeln!(out, "{} {end}", def.name);
        }
        let jobs = self.jobs().clone();
        render_jobs(&mut out, &jobs);
        out
    }
}

fn render_requests(out: &mut String, requests: &Requests) {
    if requests.is_empty() {
        return;
    }
    let series_of = || {
        requests.iter().flat_map(|(route, by_route)| {
            by_route
                .iter()
                .map(move |((method, code), series)| ([route.as_str(), method, code], series))
        })
    };
    header(out, &HTTP_REQUESTS);
    for (key, series) in series_of() {
        let labels = label_text(HTTP_REQUESTS.labels, &key);
        number(out, HTTP_REQUESTS.name, &labels, series.count);
    }
    header(out, &HTTP_REQUEST_DURATION);
    for (key, series) in series_of() {
        let labels = label_text(HTTP_REQUEST_DURATION.labels, &key);
        histogram(out, HTTP_REQUEST_DURATION.name, &labels, series);
    }
}

fn render_jobs(out: &mut String, jobs: &JobSeries) {
    if !jobs.runs.is_empty() {
        header(out, &JOBS_RUNS);
        for ((state, trigger), count) in &jobs.runs {
            let labels = label_text(JOBS_RUNS.labels, &[state, trigger]);
            number(out, JOBS_RUNS.name, &labels, *count);
        }
    }
    for (def, series) in [
        (&JOBS_RUN_DURATION, &jobs.run_duration),
        (&JOBS_DISPATCH_LATENCY, &jobs.dispatch_latency),
    ] {
        if series.count > 0 {
            header(out, def);
            histogram(out, def.name, "", series);
        }
    }
    if !jobs.waiting.is_empty() {
        header(out, &JOBS_WAITING);
        for (reason, count) in &jobs.waiting {
            let labels = label_text(JOBS_WAITING.labels, &[reason]);
            number(out, JOBS_WAITING.name, &labels, *count);
        }
    }
    if let Some(behind) = jobs.trigger_lag {
        header(out, &JOBS_TRIGGER_LAG);
        let seconds = behind.as_secs_f64().to_string();
        line(out, JOBS_TRIGGER_LAG.name, "", &seconds);
    }
    for (def, count) in [
        (&JOBS_LEASES_LOST, jobs.leases_lost),
        (&JOBS_LEASES_TAKEN_OVER, jobs.leases_taken_over),
    ] {
        // From 0 where the scheduler runs, so the first one shows as an increase.
        if count > 0 || !jobs.waiting.is_empty() {
            header(out, def);
            number(out, def.name, "", count);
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
    let _ = if labels.is_empty() {
        writeln!(out, "{name} {value}")
    } else {
        writeln!(out, "{name}{{{labels}}} {value}")
    };
}

/// One sample line of a whole number.
fn number(out: &mut String, name: &str, labels: &str, value: u64) {
    line(out, name, labels, &value.to_string());
}

/// The sample lines of one histogram series.
fn histogram(out: &mut String, name: &str, labels: &str, series: &Distribution) {
    let bucket = format!("{name}_bucket");
    let comma = if labels.is_empty() { "" } else { "," };
    let mut below = 0;
    for (bound, count) in series.bounds.iter().zip(&series.buckets) {
        below += count;
        let with_bound = format!("{labels}{comma}le=\"{bound}\"");
        number(out, &bucket, &with_bound, below);
    }
    let all = format!("{labels}{comma}le=\"+Inf\"");
    number(out, &bucket, &all, series.count);
    line(out, &format!("{name}_sum"), labels, &series.sum.to_string());
    number(out, &format!("{name}_count"), labels, series.count);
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
                MetricKind::Histogram => "_seconds",
                MetricKind::Gauge if def.name.ends_with("_runs") => "_runs",
                MetricKind::Gauge => "_seconds",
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
            Label::State,
            Label::Trigger,
            Label::Reason,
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
                "result",
                "state",
                "trigger",
                "reason"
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
    fn the_jobs_metrics_are_in_the_text() {
        let metrics = Metrics::new();
        metrics.job_run_ended("succeeded", "cron", Some(Duration::from_secs(7200)));
        metrics.job_run_ended("succeeded", "cron", Some(Duration::from_secs(2)));
        metrics.job_run_ended("skipped", "cron", None);
        metrics.job_attempt_started(Duration::from_millis(500));
        metrics.job_runs_waiting([("overlap", 4), ("quota", 1)]);
        metrics.job_runs_waiting([("overlap", 3), ("quota", 0)]);
        metrics.job_trigger_lag(Duration::from_secs(9));
        metrics.job_trigger_lag(Duration::from_millis(1500));
        metrics.job_leases_taken_over(2);
        let text = metrics.render();
        for wanted in [
            "krishiv_platform_jobs_runs_total{state=\"succeeded\",trigger=\"cron\"} 2",
            "krishiv_platform_jobs_runs_total{state=\"skipped\",trigger=\"cron\"} 1",
            "krishiv_platform_jobs_run_duration_seconds_bucket{le=\"5\"} 1",
            "krishiv_platform_jobs_run_duration_seconds_bucket{le=\"7200\"} 2",
            "krishiv_platform_jobs_run_duration_seconds_bucket{le=\"+Inf\"} 2",
            "krishiv_platform_jobs_run_duration_seconds_sum 7202",
            "krishiv_platform_jobs_run_duration_seconds_count 2",
            "krishiv_platform_jobs_dispatch_latency_seconds_bucket{le=\"0.5\"} 1",
            "# TYPE krishiv_platform_jobs_waiting_runs gauge",
            "krishiv_platform_jobs_waiting_runs{reason=\"overlap\"} 3",
            "krishiv_platform_jobs_waiting_runs{reason=\"quota\"} 0",
            "# TYPE krishiv_platform_jobs_trigger_lag_seconds gauge",
            "krishiv_platform_jobs_trigger_lag_seconds 1.5",
            "krishiv_platform_jobs_leases_lost_total 0",
            "krishiv_platform_jobs_leases_taken_over_total 2",
        ] {
            assert!(text.lines().any(|l| l == wanted), "{wanted}\n{text}");
        }
        assert!(!text.contains("krishiv_platform_http"), "{text}");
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
}
