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
use std::time::{Duration, Instant};

mod sandbox;

pub use sandbox::{SANDBOX_ACTIVE, SANDBOX_ORPHANS, SANDBOX_START_DURATION, SANDBOX_STOPS};

/// The content type of [`Metrics::render`]'s text: Prometheus text exposition 0.0.4.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// The upper bounds of every duration histogram, in seconds (the engine's).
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
    /// A value as it is at the scrape.
    Gauge,
    /// A distribution over [`BUCKETS`] or [`RUN_BUCKETS`].
    Histogram,
}

impl MetricKind {
    /// `counter`, `gauge` or `histogram`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::Gauge => "gauge",
            Self::Histogram => "histogram",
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
    /// What a sandbox is for.
    Profile,
    /// Which way something was made.
    Path,
    /// The class of a compute's start in the queue of starts.
    Class,
    /// Why something was refused, or why a run waits, a word of a closed list.
    Reason,
    /// A compute field that Auto moves (`idle_timeout`, `concurrency`).
    Knob,
    /// The state a run ended in.
    State,
    /// The kind of trigger that started a run.
    Trigger,
    /// The file format of a download.
    Format,
    /// The step of a repeated operation that failed, a word of a closed list.
    Step,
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
            Self::Profile => "profile",
            Self::Path => "path",
            Self::Class => "class",
            Self::Reason => "reason",
            Self::Knob => "knob",
            Self::State => "state",
            Self::Trigger => "trigger",
            Self::Format => "format",
            Self::Step => "step",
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

/// Failed steps of the secrets' hourly key rotations.
pub static SECRET_ROTATION_FAILURES: MetricDef = MetricDef {
    name: "krishiv_platform_secrets_rotation_failures_total",
    kind: MetricKind::Counter,
    labels: &[],
    help: "Steps of the secrets' hourly key rotations that failed: an organization's key not replaced or not moved to \
           the current root key, or a workspace's data keys not moved twice in a row. The log names which.",
};

/// Product-analytics events that were not written.
pub static PRODUCT_EVENTS_DROPPED: MetricDef = MetricDef {
    name: "krishiv_platform_product_events_dropped_total",
    kind: MetricKind::Counter,
    labels: &[],
    help: "Product-analytics events this process dropped: its queue was full, or the event sink did not take their \
           batch. A request is never slowed for an event.",
};

/// Snapshot summaries' counts that did not read as a number.
pub static SNAPSHOT_COUNTS_UNREADABLE: MetricDef = MetricDef {
    name: "krishiv_platform_snapshot_counts_unreadable_total",
    kind: MetricKind::Counter,
    labels: &[],
    help: "Counts of a committed snapshot's summary that were there and did not read as a number of 0 or more. The \
           commit is not refused; the table's statistics leave the number out.",
};

/// The process's count of them: the commit path holds no [`Metrics`].
static UNREADABLE_COUNTS: AtomicU64 = AtomicU64::new(0);

/// Counts a snapshot summary's count that does not read.
pub fn snapshot_count_unreadable() {
    UNREADABLE_COUNTS.fetch_add(1, Ordering::Relaxed);
}

/// Iceberg commits refused because the table had changed.
pub static ICEBERG_COMMIT_CONFLICTS: MetricDef = MetricDef {
    name: "krishiv_platform_iceberg_commit_conflicts_total",
    kind: MetricKind::Counter,
    labels: &[],
    help: "Iceberg commits refused because the table had changed since the writer read it: a requirement of the \
           commit was not met, or another commit came first. The writer reads the table again and retries. A commit \
           that failed because the object store did not answer is not counted.",
};

/// The process's count of them: the commit path holds no [`Metrics`].
static COMMIT_CONFLICTS: AtomicU64 = AtomicU64::new(0);

/// Counts a commit refused because the table had changed.
pub fn iceberg_commit_conflict() {
    COMMIT_CONFLICTS.fetch_add(1, Ordering::Relaxed);
}

/// The limit on computes that start at once.
pub static START_SLOTS: MetricDef = MetricDef {
    name: "krishiv_platform_admission_start_slots",
    kind: MetricKind::Gauge,
    labels: &[],
    help: "How many computes of the install may start at once now (the limit follows how long starts take). One \
           number for the install, read from the database at the scrape: every `platformd` process shows the same, \
           so do not add them up. Absent when the read failed.",
};

/// The starts that wait.
pub static STARTS_QUEUED: MetricDef = MetricDef {
    name: "krishiv_platform_admission_starts_queued",
    kind: MetricKind::Gauge,
    labels: &[],
    help: "Computes of the install whose start waits for a slot, those whose place is kept for a client that may \
           come back among them. Read as `krishiv_platform_admission_start_slots` is.",
};

/// How long starts waited for their slot.
pub static START_WAIT: MetricDef = MetricDef {
    name: "krishiv_platform_admission_wait_seconds",
    kind: MetricKind::Histogram,
    labels: &[Label::Class],
    help: "Seconds from the request of a compute's start to its slot, for the starts this process gave one; a start \
           that got none is not in it. `class` is `restore` (a compute that was running), `interactive`, `job` or \
           `warm`.",
};

/// The starts the queue did not take.
pub static STARTS_REFUSED: MetricDef = MetricDef {
    name: "krishiv_platform_admission_refused_total",
    kind: MetricKind::Counter,
    labels: &[Label::Class, Label::Reason],
    help: "Starts this process refused because the queue of starts was full. `class` as for the wait; `reason` is \
           `over_share` (the workspace or the organization has its part of the queue) or `degraded` (the whole \
           install is the cause). A start that was in the queue and lost its place to another one is not in it.",
};

/// Connections the program TLS listener closed before their handshake because a limit was reached.
pub static PROGRAMS_TLS_REFUSED: MetricDef = MetricDef {
    name: "krishiv_platform_programs_tls_refused_total",
    kind: MetricKind::Counter,
    labels: &[Label::Reason],
    help: "Connections the program TLS listener closed at once because a limit was reached. `reason` is \
           `peer_cap` (the connections without a verified program certificate from that address), `unproven_cap` (all \
           connections without one) or `cap` (all connections).",
};

/// The changes Auto made.
pub static AUTO_DECISIONS: MetricDef = MetricDef {
    name: "krishiv_platform_auto_decisions_total",
    kind: MetricKind::Counter,
    labels: &[Label::Knob, Label::Reason],
    help: "Changes this process's Auto loop made to a compute's field. `knob` is `idle_timeout` or `concurrency`; \
           `reason` is `idle_unused` (three idle stops no one came back after: shorter), `idle_returned` (someone came \
           back soon after one: longer), `install_max` (Auto's value was above a lowered install maximum), \
           `queue_wait`, `spill` or `oom`. Each is a row of the compute's decisions.",
};

/// Auto's changes held.
pub static AUTO_HELD: MetricDef = MetricDef {
    name: "krishiv_platform_auto_held_total",
    kind: MetricKind::Counter,
    labels: &[Label::Reason],
    help: "`concurrency` changes this process's Auto loop held, one per compute and step. `reason` is `pending` (the \
           limit is not in force yet, so a change would have no effect; counted for every automatic compute, also one \
           with `concurrency` pinned or no limit set), `spill` or `oom` (the window agreed with a \
           raise, but a query spilled or was aborted out of memory). A held change writes no decision.",
};

/// Refused access checks.
pub static ACCESS_CHECK_REFUSED: MetricDef = MetricDef {
    name: "krishiv_platform_access_check_refused_total",
    kind: MetricKind::Counter,
    labels: &[Label::Reason],
    help: "Sessions a compute asked about (`access:check`), and grant renewals, that were refused. `reason` is \
           `no_run` (the principal holds no `RUN` on the compute, or cannot see it), `token_not_live` or \
           `actor_mismatch`, each also an audit record, or `unknown_subject`, \
           `program_not_allowed` or `unknown_grant` (the renewal names no live grant of this session), which leave \
           none, or `deactivated` (the principal is deactivated, deleted or gone from the workspace), recorded only \
           when the `RUN` check found it. The compute is not a label: its own log names the session. A check or \
           renewal answered with an error is not counted here.",
};

/// Auto's steps that failed.
pub static AUTO_STEP_ERRORS: MetricDef = MetricDef {
    name: "krishiv_platform_auto_step_errors_total",
    kind: MetricKind::Counter,
    labels: &[],
    help: "Steps of this process's Auto loop that failed for one compute (logged as `auto_step_failed` with the \
           compute); the other computes' steps go on, and the compute's next step is a minute later.",
};

/// The bytes of result downloads.
pub static RESULT_DOWNLOAD_BYTES: MetricDef = MetricDef {
    name: "krishiv_platform_result_download_bytes_total",
    kind: MetricKind::Counter,
    labels: &[Label::Format],
    help: "Bytes of statement results this process sent as files, by `format` (`csv` or `parquet`).",
};

/// The result downloads cut short.
pub static RESULT_DOWNLOAD_CUT: MetricDef = MetricDef {
    name: "krishiv_platform_result_download_cut_total",
    kind: MetricKind::Counter,
    labels: &[Label::Format],
    help: "Downloads of a statement's result this process ended before the file was whole, by `format`: a later page \
           could not be read, or the result has more rows than the workspace's `results.download_max_rows`. The \
           client sees a broken transfer. One the client itself ended is not in it.",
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
           copy that runs the scheduler reports the whole install's number: take one copy's, not the sum. A copy that \
           cannot read it keeps its last value.",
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

/// Batches of records ingest took or refused.
pub static RECORDS_BATCHES: MetricDef = MetricDef {
    name: "krishiv_platform_records_ingest_batches_total",
    kind: MetricKind::Counter,
    labels: &[Label::Result],
    help: "Record batches this copy's ingest answered, by `result`: `taken`, or `refused` whole.",
};

/// Records of the batches ingest took.
pub static RECORDS_INGESTED: MetricDef = MetricDef {
    name: "krishiv_platform_records_ingest_records_total",
    kind: MetricKind::Counter,
    labels: &[Label::Result],
    help: "Records of the batches taken, by `result`: `applied`, `duplicate` (at or below the stored position), \
           `stale`, `late`, `rejected` (the database refused the values), `partial` (a major ingest does not know), \
           `invalid` (not an engine event), `unknown_state`.",
};

/// Records outside the kept window.
pub static RECORDS_OUT_OF_WINDOW: MetricDef = MetricDef {
    name: "krishiv_platform_records_out_of_window_total",
    kind: MetricKind::Counter,
    labels: &[Label::Reason],
    help: "Records not stored for their time, by `reason`: `records_too_old` or `records_clock_ahead`.",
};

/// Records posts from a collector that had stopped reading because its buffer was full.
pub static RECORDS_COLLECTOR_BUFFER_FULL: MetricDef = MetricDef {
    name: "krishiv_platform_records_collector_buffer_full_total",
    kind: MetricKind::Counter,
    labels: &[],
    help: "Accepted records posts from a collector whose buffer is full, so it has stopped reading \
           (`krishiv_collector_buffer_full`).",
};

/// What a copy's records ingest counted since it started, for `/metrics`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecordsIngest {
    /// Batches taken.
    pub taken: u64,
    /// Batches refused whole.
    pub refused: u64,
    /// Records that changed a row.
    pub applied: u64,
    /// Records already stored.
    pub duplicate: u64,
    /// Records the order rules refused.
    pub stale: u64,
    /// Records that came too late for their row.
    pub late: u64,
    /// Records the database refused.
    pub rejected: u64,
    /// Events of a major ingest does not know.
    pub partial: u64,
    /// Lines that are not engine events.
    pub invalid: u64,
    /// End records with a state the history does not hold.
    pub unknown_state: u64,
    /// Records of a dropped day.
    pub too_old: u64,
    /// Records past the window.
    pub clock_ahead: u64,
    /// Accepted posts from a collector whose buffer is full.
    pub buffer_full: u64,
}

/// Statement token exchanges refused by a rate limit.
pub static STATEMENT_EXCHANGES_LIMITED: MetricDef = MetricDef {
    name: "krishiv_platform_statement_exchanges_limited_total",
    kind: MetricKind::Counter,
    labels: &[Label::Reason],
    help: "Statement token exchanges (`POST /internal/compute/v1/statement/token`) this process refused by a rate \
           limit, by `reason`: `peer_address` (too many unverified assertions from one address) or `member` (too \
           many verified assertions of one engine member). A refused exchange writes no audit record; this counts \
           them instead.",
};

/// Resource-group documents that did not reach a member.
pub static COMPUTE_GROUP_ERRORS: MetricDef = MetricDef {
    name: "krishiv_platform_compute_group_errors_total",
    kind: MetricKind::Counter,
    labels: &[Label::Step, Label::Reason],
    help: "Passes of this process that could not put a compute's resource-group document on a running member; the \
           member keeps the groups it has (none when it is new, so no limit) and the next pass tries again. `step` \
           is `read` (the document could not be made) or `write` (the member did not take it); `reason` is \
           `timeout`, `unavailable`, `invalid`, `not_found`, `not_supported` or `foreign_ref`.",
};

/// Orphans the last sweep left.
pub static COMPUTE_ORPHANS: MetricDef = MetricDef {
    name: "krishiv_platform_compute_orphan_objects",
    kind: MetricKind::Gauge,
    labels: &[],
    help: "Objects of compute members that are over, or that no member knows, which the compute backend still \
           held after this copy's last sweep (every 5 minutes; each is left for 10 minutes, then removed), \
           and users of `compute.local_users` held back with them. Every copy reports the same objects: take \
           the highest, not the sum. Above 0 for a day means a removal keeps failing: the log's \
           `compute_orphan_failed` lines say why. Absent until the first sweep.",
};

/// What the orphan sweep could not do.
pub static COMPUTE_ORPHAN_FAILURES: MetricDef = MetricDef {
    name: "krishiv_platform_compute_orphan_failures_total",
    kind: MetricKind::Counter,
    labels: &[Label::Step],
    help: "Steps of the orphan sweep that failed or took over 2 minutes. `step` is `look` (the backend's list or \
           the members' rows: nothing was removed, and the orphans' gauge keeps its last value), `remove` (one \
           member's removal) or `record` (the removal is done, its event and freed user are not written). Each is \
           tried again by the next sweep; the log's `compute_sweep_failed` and `compute_orphan_failed` lines say \
           why.",
};

/// Alert evaluations that were kept.
pub static ALERT_EVALUATIONS: MetricDef = MetricDef {
    name: "krishiv_platform_dashboards_alert_evaluations_total",
    kind: MetricKind::Counter,
    labels: &[Label::Result],
    help: "Evaluations of alerts on saved queries, counted by the copy that recorded them; `result` is the alert's \
           state after it: `ok` (the condition does not hold, or not for long enough yet), `triggered`, `no_data` or \
           `error` (the query failed, or the alert may not run it). One whose alert changed meanwhile is not in it.",
};

/// The emails of the alerts.
pub static ALERT_MAILS: MetricDef = MetricDef {
    name: "krishiv_platform_dashboards_alert_mails_total",
    kind: MetricKind::Counter,
    labels: &[Label::Result],
    help: "Emails of alerts, counted by the copy that handled them; `result` is `sent` (the organization's mail server \
           took it), `retried` (it did not, or the day's emails are used up, and the email is tried again), `failed` \
           (not tried again) or `skipped` (the organization has no mail server, the person may not get it any more, or was not told that the alert \
           triggered). An email that is tried again counts at each attempt.",
};

/// How late alert evaluations started.
pub static ALERT_START_DELAY: MetricDef = MetricDef {
    name: "krishiv_platform_dashboards_alert_start_delay_seconds",
    kind: MetricKind::Histogram,
    labels: &[],
    help: "Seconds from the time an alert was due to the start of its evaluation. The evaluator looks every 10 \
           seconds, so up to 10 is usual. An alert that may not run starts nothing and is not in it.",
};

/// The alerts that fire.
pub static ALERTS_FIRING: MetricDef = MetricDef {
    name: "krishiv_platform_dashboards_alerts_firing",
    kind: MetricKind::Gauge,
    labels: &[],
    help: "Alerts of the install that triggered and whose condition no evaluation has seen end. One copy of \
           `platformd` evaluates at a time and reports the whole install's number; a copy that has not evaluated \
           for a minute reports none. During a change of copies two may report it: take the maximum, not the sum.",
};

/// How long [`ALERTS_FIRING`] is reported after it was counted.
const FIRING_HOLDS: Duration = Duration::from_secs(60);

/// Every metric, in the order the text and the reference show them.
pub static CATALOGUE: &[&MetricDef] = &[
    &HTTP_REQUESTS,
    &HTTP_REQUEST_DURATION,
    &INSTALL_AUTHORITY_RENEWAL_FAILURES,
    &INSTALL_AUTHORITY_NOT_AFTER,
    &SANDBOX_ACTIVE,
    &SANDBOX_START_DURATION,
    &SANDBOX_STOPS,
    &SANDBOX_ORPHANS,
    &AGENT_SESSIONS_ENDED,
    &SECRET_ROTATION_FAILURES,
    &PRODUCT_EVENTS_DROPPED,
    &SNAPSHOT_COUNTS_UNREADABLE,
    &RECORDS_BATCHES,
    &RECORDS_INGESTED,
    &RECORDS_OUT_OF_WINDOW,
    &RECORDS_COLLECTOR_BUFFER_FULL,
    &ICEBERG_COMMIT_CONFLICTS,
    &START_SLOTS,
    &STARTS_QUEUED,
    &START_WAIT,
    &STARTS_REFUSED,
    &PROGRAMS_TLS_REFUSED,
    &ACCESS_CHECK_REFUSED,
    &AUTO_DECISIONS,
    &AUTO_HELD,
    &AUTO_STEP_ERRORS,
    &RESULT_DOWNLOAD_BYTES,
    &RESULT_DOWNLOAD_CUT,
    &JOBS_RUNS,
    &JOBS_RUN_DURATION,
    &JOBS_DISPATCH_LATENCY,
    &JOBS_WAITING,
    &JOBS_TRIGGER_LAG,
    &JOBS_LEASES_LOST,
    &JOBS_LEASES_TAKEN_OVER,
    &STATEMENT_EXCHANGES_LIMITED,
    &COMPUTE_GROUP_ERRORS,
    &COMPUTE_ORPHANS,
    &COMPUTE_ORPHAN_FAILURES,
    &ALERT_EVALUATIONS,
    &ALERT_MAILS,
    &ALERT_START_DELAY,
    &ALERTS_FIRING,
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

impl Default for Distribution {
    fn default() -> Self {
        Self::new(BUCKETS)
    }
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

/// The install's queue of compute starts at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartQueue {
    /// [`START_SLOTS`].
    pub slots: u64,
    /// [`STARTS_QUEUED`].
    pub queued: u64,
}

/// What the process counted of the queue of compute starts.
#[derive(Debug, Clone, Default)]
struct Starts {
    /// By class.
    waits: BTreeMap<&'static str, Distribution>,
    /// By class and reason.
    refused: BTreeMap<(&'static str, &'static str), u64>,
}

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
    sandboxes: Mutex<sandbox::Sandboxes>,
    agent_sessions_ended: AtomicU64,
    secret_rotations_failed: AtomicU64,
    product_events_dropped: AtomicU64,
    starts: Mutex<Starts>,
    jobs: Mutex<JobSeries>,
    auto: Mutex<AutoCounts>,
    downloads: Mutex<Downloads>,
    records: Mutex<RecordsIngest>,
    exchanges_limited: Mutex<BTreeMap<&'static str, u64>>,
    /// By step and reason.
    group_errors: Mutex<BTreeMap<(&'static str, &'static str), u64>>,
    /// `None` until a sweep ended.
    orphans: Mutex<Option<u64>>,
    /// By step.
    orphan_failures: Mutex<BTreeMap<&'static str, u64>>,
    /// By reason.
    access_refused: Mutex<BTreeMap<&'static str, u64>>,
    alerts: Mutex<Alerts>,
}

/// The downloads of results, by format.
#[derive(Debug, Clone, Default)]
struct Downloads {
    bytes: BTreeMap<&'static str, u64>,
    cut: BTreeMap<&'static str, u64>,
}

/// What Auto's loop counted.
#[derive(Debug, Clone, Default)]
struct AutoCounts {
    /// By knob and reason.
    decisions: BTreeMap<(&'static str, &'static str), u64>,
    /// By reason.
    held: BTreeMap<&'static str, u64>,
    failed: u64,
}

/// The series of the alerts' evaluator.
#[derive(Debug, Clone, Default)]
struct Alerts {
    /// By the state after the evaluation.
    evaluations: BTreeMap<&'static str, u64>,
    mails: BTreeMap<&'static str, u64>,
    start_delay: Distribution,
    /// The number, and when it was counted.
    firing: Option<(u64, Instant)>,
}

/// The install authority's series.
#[derive(Debug, Clone, Default)]
struct InstallAuthority {
    failures: BTreeMap<&'static str, u64>,
    not_after: Option<u64>,
    /// [`PROGRAMS_TLS_REFUSED`], by reason.
    programs_tls_refused: BTreeMap<&'static str, u64>,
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

    fn alerts(&self) -> MutexGuard<'_, Alerts> {
        self.alerts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts an alert's evaluation that was kept, by the state after it.
    pub fn alert_evaluated(&self, state: &'static str) {
        *self.alerts().evaluations.entry(state).or_default() += 1;
    }

    /// Counts `count` emails of alerts by what came of them.
    pub fn alert_mails(&self, result: &'static str, count: u64) {
        if count > 0 {
            *self.alerts().mails.entry(result).or_default() += count;
        }
    }

    /// Counts the start of an alert's evaluation, `late` after the alert was due.
    pub fn alert_started(&self, late: Duration) {
        self.alerts().start_delay.observe(late.as_secs_f64());
    }

    /// Sets how many alerts of the install fire now.
    pub fn alerts_firing(&self, count: u64) {
        self.alerts().firing = Some((count, Instant::now()));
    }

    /// Counts a failed renewal of the install authority, by why it failed.
    pub fn install_authority_renewal_failed(&self, result: &'static str) {
        *self.authority().failures.entry(result).or_default() += 1;
    }

    /// Sets when the install authority's certificates end, in seconds since the epoch.
    pub fn install_authority_not_after(&self, unix_seconds: u64) {
        self.authority().not_after = Some(unix_seconds);
    }

    /// Counts one connection the program TLS listener refused, by the limit it reached.
    pub fn programs_tls_refused(&self, reason: &'static str) {
        *self
            .authority()
            .programs_tls_refused
            .entry(reason)
            .or_default() += 1;
    }

    /// Counts engine sessions ended because their agent is suspended.
    pub fn agent_sessions_ended(&self, sessions: u64) {
        self.agent_sessions_ended
            .fetch_add(sessions, Ordering::Relaxed);
    }

    /// Counts failed steps of the secrets' key rotations.
    pub fn secret_rotations_failed(&self, steps: u64) {
        self.secret_rotations_failed
            .fetch_add(steps, Ordering::Relaxed);
    }

    /// Counts product-analytics events that were not written.
    pub fn product_events_dropped(&self, events: u64) {
        self.product_events_dropped
            .fetch_add(events, Ordering::Relaxed);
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
        let series = by_route.entry((method, code)).or_default();
        series.observe(took.as_secs_f64());
    }

    fn starts(&self) -> MutexGuard<'_, Starts> {
        self.starts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts one start of a compute that got its slot after `waited`.
    pub fn start_admitted(&self, class: &'static str, waited: Duration) {
        self.starts()
            .waits
            .entry(class)
            .or_default()
            .observe(waited.as_secs_f64());
    }

    /// Counts one start of a compute that the full queue did not take.
    pub fn start_refused(&self, class: &'static str, reason: &'static str) {
        *self.starts().refused.entry((class, reason)).or_default() += 1;
    }

    fn access_refusals(&self) -> MutexGuard<'_, BTreeMap<&'static str, u64>> {
        self.access_refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts one session a compute was told not to open, by reason.
    pub fn access_check_refused(&self, reason: &'static str) {
        *self.access_refusals().entry(reason).or_default() += 1;
    }

    fn auto(&self) -> MutexGuard<'_, AutoCounts> {
        self.auto.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts one change Auto made, by knob and reason.
    pub fn auto_decision(&self, knob: &'static str, reason: &'static str) {
        *self.auto().decisions.entry((knob, reason)).or_default() += 1;
    }

    /// Counts one change Auto held, by reason.
    pub fn auto_held(&self, reason: &'static str) {
        *self.auto().held.entry(reason).or_default() += 1;
    }

    /// Counts one step of Auto's that failed.
    pub fn auto_step_failed(&self) {
        self.auto().failed += 1;
    }

    fn downloads(&self) -> MutexGuard<'_, Downloads> {
        self.downloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts `bytes` of a result sent as a file of `format`.
    pub fn result_download_bytes(&self, format: &'static str, bytes: u64) {
        *self.downloads().bytes.entry(format).or_default() += bytes;
    }

    /// Counts one download of `format` that ended before its file was whole.
    pub fn result_download_cut(&self, format: &'static str) {
        *self.downloads().cut.entry(format).or_default() += 1;
    }

    /// Counts one statement token exchange a rate limit refused, by reason.
    pub fn statement_exchange_limited(&self, reason: &'static str) {
        *self
            .exchanges_limited
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(reason)
            .or_default() += 1;
    }

    /// Counts one pass that could not put a compute's resource-group document on a member, by step and reason.
    pub fn compute_group_error(&self, step: &'static str, reason: &'static str) {
        *self
            .group_errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry((step, reason))
            .or_default() += 1;
    }

    /// Sets how many orphans the last sweep left.
    pub fn compute_orphans(&self, left: u64) {
        *self.orphans.lock().unwrap_or_else(PoisonError::into_inner) = Some(left);
    }

    /// Counts a step of the orphan sweep that failed: `look`, `remove` or `record`.
    pub fn compute_orphan_failed(&self, step: &'static str) {
        *self
            .orphan_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(step)
            .or_default() += 1;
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

    /// Takes the records ingest's totals as they are now; the next render shows them.
    pub fn records_ingest(&self, totals: RecordsIngest) {
        *self.records.lock().unwrap_or_else(PoisonError::into_inner) = totals;
    }

    /// The Prometheus text of every metric that has a series.
    #[must_use]
    pub fn render(&self) -> String {
        self.render_with(None)
    }

    /// [`Metrics::render`] with the queue of starts as it is now; `None` when it could not be read.
    #[must_use]
    pub fn render_with(&self, queue: Option<StartQueue>) -> String {
        let mut out = String::new();
        self.render_requests(&mut out);
        if let Some(queue) = queue {
            for (def, value) in [(&START_SLOTS, queue.slots), (&STARTS_QUEUED, queue.queued)] {
                header(&mut out, def);
                let _ = writeln!(out, "{} {value}", def.name);
            }
        }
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
        self.render_sandboxes(&mut out);
        let ended = self.agent_sessions_ended.load(Ordering::Relaxed);
        if ended > 0 {
            let def = &AGENT_SESSIONS_ENDED;
            header(&mut out, def);
            let _ = writeln!(out, "{} {ended}", def.name);
        }
        let failed = self.secret_rotations_failed.load(Ordering::Relaxed);
        if failed > 0 {
            let def = &SECRET_ROTATION_FAILURES;
            header(&mut out, def);
            let _ = writeln!(out, "{} {failed}", def.name);
        }
        let dropped = self.product_events_dropped.load(Ordering::Relaxed);
        if dropped > 0 {
            let def = &PRODUCT_EVENTS_DROPPED;
            header(&mut out, def);
            let _ = writeln!(out, "{} {dropped}", def.name);
        }
        let unreadable = UNREADABLE_COUNTS.load(Ordering::Relaxed);
        if unreadable > 0 {
            let def = &SNAPSHOT_COUNTS_UNREADABLE;
            header(&mut out, def);
            let _ = writeln!(out, "{} {unreadable}", def.name);
        }
        let conflicts = COMMIT_CONFLICTS.load(Ordering::Relaxed);
        if conflicts > 0 {
            let def = &ICEBERG_COMMIT_CONFLICTS;
            header(&mut out, def);
            let _ = writeln!(out, "{} {conflicts}", def.name);
        }

        let records = *self.records.lock().unwrap_or_else(PoisonError::into_inner);
        render_records(&mut out, &records);

        let starts = self.starts().clone();
        if !starts.waits.is_empty() {
            let series = starts
                .waits
                .iter()
                .map(|(class, series)| ([*class], series));
            histogram(&mut out, &START_WAIT, series);
        }
        if !starts.refused.is_empty() {
            header(&mut out, &STARTS_REFUSED);
            for ((class, reason), count) in &starts.refused {
                let labels = label_text(STARTS_REFUSED.labels, &[class, reason]);
                line(&mut out, STARTS_REFUSED.name, &labels, &count.to_string());
            }
        }
        if !authority.programs_tls_refused.is_empty() {
            let def = &PROGRAMS_TLS_REFUSED;
            header(&mut out, def);
            for (reason, count) in &authority.programs_tls_refused {
                let labels = label_text(def.labels, &[reason]);
                number(&mut out, def.name, &labels, *count);
            }
        }
        let refused = self.access_refusals().clone();
        if !refused.is_empty() {
            header(&mut out, &ACCESS_CHECK_REFUSED);
            for (reason, count) in &refused {
                let labels = label_text(ACCESS_CHECK_REFUSED.labels, &[reason]);
                number(&mut out, ACCESS_CHECK_REFUSED.name, &labels, *count);
            }
        }
        let auto = self.auto().clone();
        if !auto.decisions.is_empty() {
            header(&mut out, &AUTO_DECISIONS);
            for ((knob, reason), count) in &auto.decisions {
                let labels = label_text(AUTO_DECISIONS.labels, &[knob, reason]);
                line(&mut out, AUTO_DECISIONS.name, &labels, &count.to_string());
            }
        }
        if !auto.held.is_empty() {
            header(&mut out, &AUTO_HELD);
            for (reason, count) in &auto.held {
                let labels = label_text(AUTO_HELD.labels, &[reason]);
                line(&mut out, AUTO_HELD.name, &labels, &count.to_string());
            }
        }
        if auto.failed > 0 {
            header(&mut out, &AUTO_STEP_ERRORS);
            let _ = writeln!(out, "{} {}", AUTO_STEP_ERRORS.name, auto.failed);
        }
        let downloads = self.downloads().clone();
        for (def, counts) in [
            (&RESULT_DOWNLOAD_BYTES, &downloads.bytes),
            (&RESULT_DOWNLOAD_CUT, &downloads.cut),
        ] {
            if !counts.is_empty() {
                header(&mut out, def);
            }
            for (format, count) in counts {
                let labels = label_text(def.labels, &[format]);
                line(&mut out, def.name, &labels, &count.to_string());
            }
        }
        let jobs = self.jobs().clone();
        render_jobs(&mut out, &jobs);
        let limited = self
            .exchanges_limited
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !limited.is_empty() {
            let def = &STATEMENT_EXCHANGES_LIMITED;
            header(&mut out, def);
            for (reason, count) in &limited {
                let labels = label_text(def.labels, &[reason]);
                line(&mut out, def.name, &labels, &count.to_string());
            }
        }
        let group_errors = self
            .group_errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !group_errors.is_empty() {
            let def = &COMPUTE_GROUP_ERRORS;
            header(&mut out, def);
            for ((step, reason), count) in &group_errors {
                let labels = label_text(def.labels, &[step, reason]);
                line(&mut out, def.name, &labels, &count.to_string());
            }
        }
        let orphans = *self.orphans.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = orphans {
            let def = &COMPUTE_ORPHANS;
            header(&mut out, def);
            line(&mut out, def.name, "", &n.to_string());
        }
        let orphan_failures = self
            .orphan_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !orphan_failures.is_empty() {
            let def = &COMPUTE_ORPHAN_FAILURES;
            header(&mut out, def);
            for (step, count) in &orphan_failures {
                let labels = label_text(def.labels, &[step]);
                line(&mut out, def.name, &labels, &count.to_string());
            }
        }
        self.render_alerts(&mut out);
        out
    }

    fn render_alerts(&self, out: &mut String) {
        let alerts = self.alerts().clone();
        for (def, counts) in [
            (&ALERT_EVALUATIONS, &alerts.evaluations),
            (&ALERT_MAILS, &alerts.mails),
        ] {
            if counts.is_empty() {
                continue;
            }
            header(out, def);
            for (result, count) in counts {
                let labels = label_text(def.labels, &[result]);
                line(out, def.name, &labels, &count.to_string());
            }
        }
        if alerts.start_delay.count > 0 {
            let series = std::iter::once(([], &alerts.start_delay));
            histogram(out, &ALERT_START_DELAY, series);
        }
        if let Some((count, counted)) = alerts.firing
            && counted.elapsed() < FIRING_HOLDS
        {
            header(out, &ALERTS_FIRING);
            line(out, ALERTS_FIRING.name, "", &count.to_string());
        }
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
        histogram(out, &HTTP_REQUEST_DURATION, series_of());
    }
}

/// The series of the records ingest that have counted something.
fn render_records(out: &mut String, r: &RecordsIngest) {
    let families: [(&MetricDef, &[(&str, u64)]); 3] = [
        (
            &RECORDS_BATCHES,
            &[("taken", r.taken), ("refused", r.refused)],
        ),
        (
            &RECORDS_INGESTED,
            &[
                ("applied", r.applied),
                ("duplicate", r.duplicate),
                ("stale", r.stale),
                ("late", r.late),
                ("rejected", r.rejected),
                ("partial", r.partial),
                ("invalid", r.invalid),
                ("unknown_state", r.unknown_state),
            ],
        ),
        (
            &RECORDS_OUT_OF_WINDOW,
            &[
                ("records_too_old", r.too_old),
                ("records_clock_ahead", r.clock_ahead),
            ],
        ),
    ];
    for (def, series) in families {
        if series.iter().all(|(_, count)| *count == 0) {
            continue;
        }
        header(out, def);
        for (value, count) in series.iter().filter(|(_, count)| *count > 0) {
            number(out, def.name, &label_text(def.labels, &[value]), *count);
        }
    }
    if r.buffer_full > 0 {
        header(out, &RECORDS_COLLECTOR_BUFFER_FULL);
        number(out, RECORDS_COLLECTOR_BUFFER_FULL.name, "", r.buffer_full);
    }
}

/// A histogram's header and the lines of each of its series, under its label values.
fn histogram<'a, const N: usize>(
    out: &mut String,
    def: &MetricDef,
    all_series: impl Iterator<Item = ([&'a str; N], &'a Distribution)>,
) {
    let name = def.name;
    header(out, def);
    let bucket = format!("{name}_bucket");
    for (key, series) in all_series {
        let labels = label_text(def.labels, &key);
        let mut below = 0;
        let comma = if labels.is_empty() { "" } else { "," };
        for (bound, count) in series.bounds.iter().zip(&series.buckets) {
            below += count;
            let with_bound = format!("{labels}{comma}le=\"{bound}\"");
            line(out, &bucket, &with_bound, &below.to_string());
        }
        let count = series.count.to_string();
        line(out, &bucket, &format!("{labels}{comma}le=\"+Inf\""), &count);
        line(
            out,
            &format!("{name}_sum"),
            &labels,
            &series.sum.to_string(),
        );
        line(out, &format!("{name}_count"), &labels, &count);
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
            histogram(out, def, std::iter::once(([], series)));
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

/// The metrics reference (`docs/reference/platform-metrics.md`), written from [`CATALOGUE`].
#[must_use]
pub fn reference() -> String {
    let mut out = String::from(
        "---\n\
         description: \"Every metric platformd and krishiv-dataplane serve, with its type, labels and meaning.\"\n---\n\n\
         # Platform metrics\n\n\
         Written from the registry in `crates/krishiv-platform-telemetry`; do not edit by hand. `platformd` \
         serves them\nin Prometheus text at `GET /metrics` on its ops listener, and `krishiv-dataplane` those of its own \
         requests;\n`krishiv-router` has no ops listener and serves none.\nA request whose client goes away before the answer is not counted, nor one the forwarded-address rule refuses\n\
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
                // A number of things has no unit; its name must not read as a counter's.
                MetricKind::Gauge => {
                    assert!(!def.name.ends_with("_total"), "{}", def.name);
                    ""
                }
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
    fn the_records_ingest_series_render_once_counted() {
        let metrics = Metrics::new();
        assert!(!metrics.render().contains("krishiv_platform_records_"));
        metrics.records_ingest(RecordsIngest {
            taken: 2,
            applied: 5,
            too_old: 1,
            buffer_full: 3,
            ..RecordsIngest::default()
        });
        let text = metrics.render();
        for line in [
            "krishiv_platform_records_ingest_batches_total{result=\"taken\"} 2",
            "krishiv_platform_records_ingest_records_total{result=\"applied\"} 5",
            "krishiv_platform_records_out_of_window_total{reason=\"records_too_old\"} 1",
            "krishiv_platform_records_collector_buffer_full_total 3",
        ] {
            assert!(text.contains(line), "{line} in:\n{text}");
        }
        assert!(!text.contains("result=\"refused\""));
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
            Label::Profile,
            Label::Path,
            Label::Class,
            Label::Reason,
            Label::State,
            Label::Trigger,
            Label::Knob,
            Label::Format,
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
                "profile",
                "path",
                "class",
                "reason",
                "state",
                "trigger",
                "knob",
                "format"
            ]
        );
    }

    #[test]
    fn nothing_counted_renders_nothing() {
        assert_eq!(Metrics::new().render(), "");
    }

    #[test]
    fn the_queue_of_starts_has_its_gauges_waits_and_refusals() {
        let metrics = Metrics::new();
        metrics.start_admitted("interactive", Duration::from_secs(2));
        metrics.start_admitted("interactive", Duration::ZERO);
        metrics.start_refused("job", "over_share");
        metrics.start_refused("job", "over_share");
        let text = metrics.render_with(Some(StartQueue {
            slots: 4,
            queued: 0,
        }));
        let name = "krishiv_platform_admission";
        for wanted in [
            format!("# TYPE {name}_start_slots gauge"),
            format!("{name}_start_slots 4"),
            format!("{name}_starts_queued 0"),
            format!("{name}_wait_seconds_bucket{{class=\"interactive\",le=\"1\"}} 1"),
            format!("{name}_wait_seconds_bucket{{class=\"interactive\",le=\"2.5\"}} 2"),
            format!("{name}_wait_seconds_sum{{class=\"interactive\"}} 2"),
            format!("{name}_refused_total{{class=\"job\",reason=\"over_share\"}} 2"),
        ] {
            assert!(text.lines().any(|l| l == wanted), "{wanted}\n{text}");
        }
        let unread = metrics.render();
        assert!(!unread.contains("start_slots"), "{unread}");
        assert!(!unread.contains("starts_queued"), "{unread}");
    }

    #[test]
    fn program_tls_refusals_count_by_reason() {
        let metrics = Metrics::new();
        metrics.programs_tls_refused("peer_cap");
        metrics.programs_tls_refused("peer_cap");
        metrics.programs_tls_refused("cap");
        let text = metrics.render();
        let name = "krishiv_platform_programs_tls_refused_total";
        for wanted in [
            format!("# TYPE {name} counter"),
            format!("{name}{{reason=\"cap\"}} 1"),
            format!("{name}{{reason=\"peer_cap\"}} 2"),
        ] {
            assert!(text.lines().any(|l| l == wanted), "{wanted}\n{text}");
        }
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
        for name in text.lines().filter_map(|l| l.strip_prefix("# TYPE ")) {
            let name = name.split(' ').next().unwrap_or_default();
            let types = text
                .lines()
                .filter(|l| l.starts_with(&format!("# TYPE {name} ")))
                .count();
            assert_eq!(types, 1, "{name} has {types} TYPE lines\n{text}");
        }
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
    fn the_alert_series_render_and_an_old_firing_number_does_not() {
        let metrics = Metrics::new();
        metrics.alert_evaluated("ok");
        metrics.alert_evaluated("ok");
        metrics.alert_evaluated("error");
        metrics.alert_mails("sent", 2);
        metrics.alert_mails("failed", 0);
        metrics.alert_started(Duration::from_secs(7));
        metrics.alerts_firing(3);
        let text = metrics.render();
        for want in [
            "krishiv_platform_dashboards_alert_evaluations_total{result=\"ok\"} 2",
            "krishiv_platform_dashboards_alert_evaluations_total{result=\"error\"} 1",
            "krishiv_platform_dashboards_alert_mails_total{result=\"sent\"} 2",
            "# TYPE krishiv_platform_dashboards_alert_start_delay_seconds histogram",
            "krishiv_platform_dashboards_alert_start_delay_seconds_bucket{le=\"5\"} 0",
            "krishiv_platform_dashboards_alert_start_delay_seconds_bucket{le=\"10\"} 1",
            "krishiv_platform_dashboards_alert_start_delay_seconds_bucket{le=\"+Inf\"} 1",
            "krishiv_platform_dashboards_alert_start_delay_seconds_sum 7",
            "krishiv_platform_dashboards_alert_start_delay_seconds_count 1",
            "# TYPE krishiv_platform_dashboards_alerts_firing gauge",
            "krishiv_platform_dashboards_alerts_firing 3",
        ] {
            assert!(text.lines().any(|line| line == want), "{want} in {text}");
        }
        assert!(!text.contains("result=\"failed\""), "{text}");
        // Another copy evaluates now: this one's number is not the install's any more.
        let Some(past) = Instant::now().checked_sub(FIRING_HOLDS) else {
            return;
        };
        metrics.alerts().firing = Some((3, past));
        let text = metrics.render();
        assert!(!text.contains("alerts_firing"), "{text}");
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
    fn the_failed_secret_rotations_render_once_one_failed() {
        let metrics = Metrics::new();
        metrics.secret_rotations_failed(0);
        assert_eq!(metrics.render(), "");
        metrics.secret_rotations_failed(1);
        metrics.secret_rotations_failed(2);
        let text = metrics.render();
        let want = "krishiv_platform_secrets_rotation_failures_total 3";
        assert!(text.lines().any(|line| line == want), "{want} in {text}");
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

    #[test]
    fn the_refused_access_checks_render_by_reason() {
        let metrics = Metrics::new();
        metrics.access_check_refused("token_not_live");
        metrics.access_check_refused("no_run");
        metrics.access_check_refused("token_not_live");
        let text = metrics.render();
        for want in [
            "# TYPE krishiv_platform_access_check_refused_total counter",
            "krishiv_platform_access_check_refused_total{reason=\"no_run\"} 1",
            "krishiv_platform_access_check_refused_total{reason=\"token_not_live\"} 2",
        ] {
            assert!(text.lines().any(|line| line == want), "{want} in {text}");
        }
    }

    #[test]
    fn the_auto_series_render() {
        let metrics = Metrics::new();
        metrics.auto_decision("idle_timeout", "idle_unused");
        metrics.auto_decision("idle_timeout", "idle_unused");
        metrics.auto_step_failed();
        metrics.auto_held("pending");
        metrics.result_download_bytes("csv", 5);
        metrics.result_download_bytes("csv", 7);
        metrics.result_download_cut("parquet");
        let text = metrics.render();
        for want in [
            "# TYPE krishiv_platform_auto_held_total counter",
            "krishiv_platform_auto_held_total{reason=\"pending\"} 1",
            "# TYPE krishiv_platform_auto_decisions_total counter",
            "krishiv_platform_auto_decisions_total{knob=\"idle_timeout\",reason=\"idle_unused\"} 2",
            "# TYPE krishiv_platform_auto_step_errors_total counter",
            "krishiv_platform_auto_step_errors_total 1",
            "krishiv_platform_result_download_bytes_total{format=\"csv\"} 12",
            "krishiv_platform_result_download_cut_total{format=\"parquet\"} 1",
        ] {
            assert!(text.lines().any(|line| line == want), "{want} in {text}");
        }
    }

    #[test]
    fn the_group_document_errors_render() {
        let metrics = Metrics::new();
        metrics.compute_group_error("write", "timeout");
        metrics.compute_group_error("read", "unavailable");
        metrics.compute_group_error("write", "timeout");
        let text = metrics.render();
        for want in [
            "# TYPE krishiv_platform_compute_group_errors_total counter",
            "krishiv_platform_compute_group_errors_total{step=\"read\",reason=\"unavailable\"} 1",
            "krishiv_platform_compute_group_errors_total{step=\"write\",reason=\"timeout\"} 2",
        ] {
            assert!(text.lines().any(|line| line == want), "{want} in {text}");
        }
    }

    #[test]
    fn the_orphans_render_once_a_sweep_ended_zero_included() {
        let metrics = Metrics::new();
        assert!(!metrics.render().contains(COMPUTE_ORPHANS.name));
        metrics.compute_orphans(2);
        metrics.compute_orphans(0);
        let text = metrics.render();
        for want in [
            "# TYPE krishiv_platform_compute_orphan_objects gauge",
            "krishiv_platform_compute_orphan_objects 0",
        ] {
            assert!(text.lines().any(|line| line == want), "{want} in {text}");
        }
    }

    #[test]
    fn the_orphan_sweeps_failures_render_by_step() {
        let metrics = Metrics::new();
        assert!(!metrics.render().contains(COMPUTE_ORPHAN_FAILURES.name));
        metrics.compute_orphan_failed("remove");
        metrics.compute_orphan_failed("look");
        metrics.compute_orphan_failed("remove");
        let text = metrics.render();
        for want in [
            "# TYPE krishiv_platform_compute_orphan_failures_total counter",
            "krishiv_platform_compute_orphan_failures_total{step=\"look\"} 1",
            "krishiv_platform_compute_orphan_failures_total{step=\"remove\"} 2",
        ] {
            assert!(text.lines().any(|line| line == want), "{want} in {text}");
        }
    }

    #[test]
    fn the_limited_statement_exchanges_render() {
        let metrics = Metrics::new();
        metrics.statement_exchange_limited("member");
        metrics.statement_exchange_limited("peer_address");
        metrics.statement_exchange_limited("peer_address");
        let text = metrics.render();
        for want in [
            "# TYPE krishiv_platform_statement_exchanges_limited_total counter",
            "krishiv_platform_statement_exchanges_limited_total{reason=\"member\"} 1",
            "krishiv_platform_statement_exchanges_limited_total{reason=\"peer_address\"} 2",
        ] {
            assert!(text.lines().any(|line| line == want), "{want} in {text}");
        }
    }
}
