// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The `registered` backend: an existing server registered by URL.
//!
//! Nothing is created. A registered compute has no members, so no `MemberSpec`, no identity directory, no
//! compute-internal token and none of the install's trust material: it is not a
//! [`ComputeBackend`](crate::backend::ComputeBackend), and the member conformance suite does not apply to it. What
//! it has is a health check every 30 s, whose last answer the compute row keeps (`health_ok`, `health_checked_at`,
//! `health_reason`), and a state that is `running` only while that answer is fresh and good. Start, stop and
//! resize are refused; idle stop does not apply (reading CS3). Its sessions are refused while a `--now` root
//! rotation left it `trust_stale`, and a program-certificate session is refused unless its admin set
//! `trusts_install_root`.

use std::fmt;
use std::future::Future;
use std::str::FromStr;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};

use crate::ParseError;

/// The class of a refused start, stop or resize of a registered compute, and of a program-certificate session to
/// one without `trusts_install_root`.
pub const KRISHIV_COMPUTE_NOT_SUPPORTED_BY_BACKEND: &str =
    "KRISHIV_COMPUTE_NOT_SUPPORTED_BY_BACKEND";
/// The class of a session refused while a registered compute is `trust_stale` (409; the API maps it).
pub const KRISHIV_COMPUTE_TRUST_STALE: &str = "KRISHIV_COMPUTE_TRUST_STALE";

/// How often the health check runs.
pub const HEALTH_INTERVAL: Duration = Duration::from_secs(30);
/// How old the last answer may be for the compute to stay `running`: three intervals, so a stalled check loop or a
/// `platformd` that was down turns the page `unreachable`, never a stale `running`.
pub const HEALTH_FRESH_FOR: SignedDuration = SignedDuration::from_secs(90);
/// How long one check waits for an answer before it counts as `timeout`, inside one interval *(mine)*.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a registered compute is `unreachable` (`computes.health_reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HealthReason {
    /// No answer yet, or the last one is older than [`HEALTH_FRESH_FOR`].
    NotChecked,
    /// The host name did not resolve.
    Dns,
    /// The host refused the connection.
    ConnectionRefused,
    /// No answer within [`PROBE_TIMEOUT`].
    Timeout,
    /// The TLS handshake failed.
    TlsRefused,
    /// The server answered, but not as a Spark Connect server.
    BadAnswer,
}

impl HealthReason {
    /// Every reason, in's order.
    pub const ALL: [Self; 6] = [
        Self::NotChecked,
        Self::Dns,
        Self::ConnectionRefused,
        Self::Timeout,
        Self::TlsRefused,
        Self::BadAnswer,
    ];

    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotChecked => "not_checked",
            Self::Dns => "dns",
            Self::ConnectionRefused => "connection_refused",
            Self::Timeout => "timeout",
            Self::TlsRefused => "tls_refused",
            Self::BadAnswer => "bad_answer",
        }
    }
}

impl fmt::Display for HealthReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HealthReason {
    type Err = ParseError;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|r| r.as_str() == word)
            .ok_or_else(|| ParseError::new("health reason", word))
    }
}

/// Why one check failed: every [`HealthReason`] but `not_checked`, which is never an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProbeFailure {
    /// The host name did not resolve.
    Dns,
    /// The host refused the connection.
    ConnectionRefused,
    /// No answer within the timeout.
    Timeout,
    /// The TLS handshake failed.
    TlsRefused,
    /// The server answered, but not as a Spark Connect server.
    BadAnswer,
}

impl ProbeFailure {
    /// The reason the compute row keeps.
    #[must_use]
    pub const fn reason(self) -> HealthReason {
        match self {
            Self::Dns => HealthReason::Dns,
            Self::ConnectionRefused => HealthReason::ConnectionRefused,
            Self::Timeout => HealthReason::Timeout,
            Self::TlsRefused => HealthReason::TlsRefused,
            Self::BadAnswer => HealthReason::BadAnswer,
        }
    }
}

/// One health check of a registered server's Spark Connect `url` (the stored, normalised form,
/// [`normalise_connect_url`](crate::registered_url::normalise_connect_url)).
pub trait HealthProbe: Send + Sync {
    /// Ask the server once, giving up after `timeout`.
    fn check(
        &self,
        url: &str,
        timeout: Duration,
    ) -> impl Future<Output = Result<(), ProbeFailure>> + Send;
}

/// The last answer, as the compute row keeps it (`health_ok`, `health_checked_at`, `health_reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthRecord {
    /// The last check answered as a Spark Connect server.
    pub ok: bool,
    /// When the last answer came; `None` before the first.
    pub checked_at: Option<Timestamp>,
    /// Why the last check failed; `None` when it passed.
    pub reason: Option<HealthReason>,
}

impl HealthRecord {
    /// A compute that was never checked: the row's defaults.
    pub const UNCHECKED: Self = Self {
        ok: false,
        checked_at: None,
        reason: None,
    };

    /// The record of one answer that came at `at`.
    #[must_use]
    pub fn of(answer: Result<(), ProbeFailure>, at: Timestamp) -> Self {
        Self {
            ok: answer.is_ok(),
            checked_at: Some(at),
            reason: answer.err().map(ProbeFailure::reason),
        }
    }
}

/// Check `url` once and record the answer at the time `now` gives once it came.
pub async fn check_once<P: HealthProbe>(
    probe: &P,
    url: &str,
    now: impl FnOnce() -> Timestamp,
) -> HealthRecord {
    let answer = probe.check(url, PROBE_TIMEOUT).await;
    HealthRecord::of(answer, now())
}

/// A registered compute's state: it never takes the seven member-derived words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RegisteredState {
    /// The last check passed and is fresh.
    Running,
    /// Anything else, with the reason the API returns as `health_reason`.
    Unreachable(HealthReason),
}

impl RegisteredState {
    /// The page state word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Unreachable(_) => "unreachable",
        }
    }

    /// `health_reason` as the API returns it: null while `running`.
    #[must_use]
    pub const fn reason(self) -> Option<HealthReason> {
        match self {
            Self::Running => None,
            Self::Unreachable(r) => Some(r),
        }
    }

    /// The state of a compute whose row holds `record`, read at `now`. An answer counts as fresh when it is at
    /// most [`HEALTH_FRESH_FOR`] away from `now` either way: one stamped further ahead (a clock stepped back)
    /// would otherwise keep a stale `running` for as long as the step.
    #[must_use]
    pub fn at(record: &HealthRecord, now: Timestamp) -> Self {
        let fresh = record
            .checked_at
            .is_some_and(|at| now.duration_since(at).abs() <= HEALTH_FRESH_FOR);
        match (fresh, record.ok, record.reason) {
            (true, true, _) => Self::Running,
            (true, false, Some(reason)) => Self::Unreachable(reason),
            _ => Self::Unreachable(HealthReason::NotChecked),
        }
    }
}

/// A compute operation a registered compute refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operation {
    /// `:start`.
    Start,
    /// `:stop`, and the idle stop.
    Stop,
    /// `:resize`.
    Resize,
    /// `:restart`.
    Restart,
}

impl Operation {
    /// The operation's name in a refusal.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Resize => "resize",
            Self::Restart => "restart",
        }
    }
}

/// A refusal of a registered compute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// A start, stop or resize: nothing of it is ours to run.
    #[error("a registered compute does not support {}", .0.as_str())]
    Operation(Operation),
    /// A program-certificate session (TM10) to a compute whose admin did not set `trusts_install_root`.
    #[error(
        "a registered compute that does not trust the install's root takes no program-certificate session"
    )]
    ProgramCertificate,
    /// Any new session while a `--now` root rotation's restart is unconfirmed.
    #[error("the registered compute's trust is stale until its restart is confirmed")]
    TrustStale,
}

impl Refusal {
    /// The error class.
    #[must_use]
    pub const fn error_class(self) -> &'static str {
        match self {
            Self::Operation(_) | Self::ProgramCertificate => {
                KRISHIV_COMPUTE_NOT_SUPPORTED_BY_BACKEND
            }
            Self::TrustStale => KRISHIV_COMPUTE_TRUST_STALE,
        }
    }
}

/// The two trust columns of a registered compute's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Trust {
    /// `trusts_install_root`: its admin configured the install authority's root, default false.
    pub trusts_install_root: bool,
    /// `trust_stale`: a `--now` root rotation's restart is unconfirmed.
    pub trust_stale: bool,
}

impl Trust {
    /// Whether `platformd` and the router send this compute a new session; `program_certificate` for a TM10
    /// pass-through session. A stale compute takes no session at all, so that refusal comes first.
    ///
    /// # Errors
    /// [`Refusal::TrustStale`] or [`Refusal::ProgramCertificate`].
    pub const fn new_session(self, program_certificate: bool) -> Result<(), Refusal> {
        if self.trust_stale {
            Err(Refusal::TrustStale)
        } else if program_certificate && !self.trusts_install_root {
            Err(Refusal::ProgramCertificate)
        } else {
            Ok(())
        }
    }

    /// Whether a root rotation's step 2 (b) counts this compute until an admin confirms its restart: only one
    /// that trusts the install's root holds anything the rotation changes.
    #[must_use]
    pub const fn counted_by_root_rotation(self) -> bool {
        self.trusts_install_root
    }
}

/// Refuse `op` on a registered compute.
///
/// # Errors
/// Always [`Refusal::Operation`].
pub const fn member_operation(op: Operation) -> Result<(), Refusal> {
    Err(Refusal::Operation(op))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(secs: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + secs).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    fn ok_at(secs: i64) -> HealthRecord {
        HealthRecord::of(Ok(()), t(secs))
    }

    #[test]
    fn never_checked_is_unreachable_not_checked() {
        assert_eq!(
            RegisteredState::at(&HealthRecord::UNCHECKED, t(0)),
            RegisteredState::Unreachable(HealthReason::NotChecked)
        );
    }

    #[test]
    fn a_good_answer_is_running_for_ninety_seconds_and_no_longer() {
        let r = ok_at(0);
        assert_eq!(RegisteredState::at(&r, t(0)), RegisteredState::Running);
        assert_eq!(RegisteredState::at(&r, t(90)), RegisteredState::Running);
        assert_eq!(
            RegisteredState::at(&r, t(91)),
            RegisteredState::Unreachable(HealthReason::NotChecked)
        );
        assert_eq!(RegisteredState::Running.reason(), None);
        assert_eq!(RegisteredState::Running.as_str(), "running");
    }

    #[test]
    fn an_answer_from_the_far_future_is_not_fresh() {
        let r = ok_at(1_000);
        assert_eq!(RegisteredState::at(&r, t(910)), RegisteredState::Running);
        assert_eq!(
            RegisteredState::at(&r, t(909)),
            RegisteredState::Unreachable(HealthReason::NotChecked)
        );
    }

    #[test]
    fn a_failed_answer_keeps_its_reason_while_fresh() {
        let r = HealthRecord::of(Err(ProbeFailure::TlsRefused), t(0));
        assert_eq!(
            r,
            HealthRecord {
                ok: false,
                checked_at: Some(t(0)),
                reason: Some(HealthReason::TlsRefused)
            }
        );
        let s = RegisteredState::at(&r, t(30));
        assert_eq!(s, RegisteredState::Unreachable(HealthReason::TlsRefused));
        assert_eq!(
            (s.as_str(), s.reason()),
            ("unreachable", Some(HealthReason::TlsRefused))
        );
        assert_eq!(
            RegisteredState::at(&r, t(120)),
            RegisteredState::Unreachable(HealthReason::NotChecked)
        );
    }

    #[test]
    fn a_failed_row_without_a_reason_reads_not_checked() {
        let r = HealthRecord {
            ok: false,
            checked_at: Some(t(0)),
            reason: None,
        };
        assert_eq!(
            RegisteredState::at(&r, t(1)),
            RegisteredState::Unreachable(HealthReason::NotChecked)
        );
    }

    #[test]
    fn every_failure_maps_to_its_word() {
        let words: Vec<&str> = [
            ProbeFailure::Dns,
            ProbeFailure::ConnectionRefused,
            ProbeFailure::Timeout,
            ProbeFailure::TlsRefused,
            ProbeFailure::BadAnswer,
        ]
        .into_iter()
        .map(|f| f.reason().as_str())
        .collect();
        assert_eq!(
            words,
            [
                "dns",
                "connection_refused",
                "timeout",
                "tls_refused",
                "bad_answer"
            ]
        );
    }

    #[test]
    fn reasons_round_trip_and_match_the_migration_list() {
        let words: Vec<&str> = HealthReason::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(
            words,
            [
                "not_checked",
                "dns",
                "connection_refused",
                "timeout",
                "tls_refused",
                "bad_answer"
            ]
        );
        for r in HealthReason::ALL {
            assert_eq!(r.as_str().parse::<HealthReason>(), Ok(r));
            assert_eq!(r.to_string(), r.as_str());
        }
        assert_eq!(
            "Timeout".parse::<HealthReason>(),
            Err(ParseError::new("health reason", "Timeout"))
        );
    }

    struct Answer(Result<(), ProbeFailure>);

    impl HealthProbe for Answer {
        async fn check(&self, url: &str, timeout: Duration) -> Result<(), ProbeFailure> {
            assert_eq!(
                (url, timeout),
                ("sc://spark.example:15002/;use_ssl=true", PROBE_TIMEOUT)
            );
            self.0
        }
    }

    #[tokio::test]
    async fn one_check_records_its_answer_at_the_time_it_came() {
        let url = "sc://spark.example:15002/;use_ssl=true";
        assert_eq!(check_once(&Answer(Ok(())), url, || t(5)).await, ok_at(5));
        assert_eq!(
            check_once(&Answer(Err(ProbeFailure::Dns)), url, || t(6)).await,
            HealthRecord::of(Err(ProbeFailure::Dns), t(6))
        );
    }

    #[test]
    fn start_stop_and_resize_are_refused_as_not_supported() {
        for op in [
            Operation::Start,
            Operation::Stop,
            Operation::Resize,
            Operation::Restart,
        ] {
            let refused = member_operation(op);
            assert_eq!(refused, Err(Refusal::Operation(op)));
            if let Err(r) = refused {
                assert_eq!(r.error_class(), KRISHIV_COMPUTE_NOT_SUPPORTED_BY_BACKEND);
                assert!(r.to_string().ends_with(op.as_str()));
            }
        }
    }

    #[test]
    fn sessions_follow_the_trust_columns() {
        let plain = Trust::default();
        assert_eq!(plain.new_session(false), Ok(()));
        assert_eq!(plain.new_session(true), Err(Refusal::ProgramCertificate));
        assert!(!plain.counted_by_root_rotation());

        let trusting = Trust {
            trusts_install_root: true,
            trust_stale: false,
        };
        assert_eq!(trusting.new_session(true), Ok(()));
        assert!(trusting.counted_by_root_rotation());

        let stale = Trust {
            trusts_install_root: true,
            trust_stale: true,
        };
        assert_eq!(stale.new_session(false), Err(Refusal::TrustStale));
        assert_eq!(stale.new_session(true), Err(Refusal::TrustStale));
        assert_eq!(
            Refusal::TrustStale.error_class(),
            KRISHIV_COMPUTE_TRUST_STALE
        );
        assert_eq!(
            Refusal::ProgramCertificate.error_class(),
            KRISHIV_COMPUTE_NOT_SUPPORTED_BY_BACKEND
        );
    }
}
