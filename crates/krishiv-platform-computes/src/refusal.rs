// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `start_refusal` and the start gate.
//!
//! `start_refusal` is a projection, not a store of truth: several causes can hold at once, each lives in its own
//! place, and one function computes the column from them in a fixed order. The start gate evaluates the same
//! causes on every call (never the stored word) and refuses while any holds.

use std::fmt;

use crate::compute_state::StopReason;

/// The error class every start-gate refusal answers with.
pub const KRISHIV_COMPUTE_STOPPED: &str = "KRISHIV_COMPUTE_STOPPED";
/// The error class of a start that found no user of `compute.local_users` (`local_users_exhausted`).
pub const KRISHIV_COMPUTE_START_FAILED: &str = "KRISHIV_COMPUTE_START_FAILED";
/// The error class of a start the queue of starts did not take (K2.2): the queue is full.
pub const KRISHIV_COMPUTE_START_QUEUE_FULL: &str = "KRISHIV_COMPUTE_START_QUEUE_FULL";
/// The error class of a start that got no start slot before its deadline (K2.2).
pub const KRISHIV_COMPUTE_START_QUEUE_TIMEOUT: &str = "KRISHIV_COMPUTE_START_QUEUE_TIMEOUT";
/// The error class of the workload rule (the name is the spec author's).
pub const KRISHIV_COMPUTE_WORKLOAD_NOT_ALLOWED: &str = "KRISHIV_COMPUTE_WORKLOAD_NOT_ALLOWED";

/// `computes.start_refusal`: why no start path may start the compute. Declared in the order the projection
/// picks the first of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StartRefusal {
    /// `deleted_at` is set. Nothing lifts it.
    Deleted,
    /// The plan does not allow it (admin run state).
    Plan,
    /// The spending cap is reached (admin run state).
    SpendingCap,
    /// A quota is reached (admin run state).
    Quota,
    /// Stopped after a crash loop; only `:start` lifts it.
    CrashLoop,
    /// Cloud: the organisation's certificate is in backoff; the certificate's `issued` transaction lifts it.
    CertificateUnavailable,
    /// A person stopped it; only `:start` lifts it.
    StoppedByUser,
}

impl StartRefusal {
    /// Every refusal, in the projection's order.
    pub const ORDER: [Self; 7] = [
        Self::Deleted,
        Self::Plan,
        Self::SpendingCap,
        Self::Quota,
        Self::CrashLoop,
        Self::CertificateUnavailable,
        Self::StoppedByUser,
    ];

    /// The stored word, also the word in a `KRISHIV_COMPUTE_STOPPED` refusal.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deleted => "deleted",
            Self::Plan => "plan",
            Self::SpendingCap => "spending_cap",
            Self::Quota => "quota",
            Self::CrashLoop => "crash_loop",
            Self::CertificateUnavailable => "certificate_unavailable",
            Self::StoppedByUser => "stopped_by_user",
        }
    }
}

impl fmt::Display for StartRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The causes, each read from where it lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RefusalCauses {
    /// `computes.deleted_at` is set.
    pub deleted: bool,
    /// The admin run state refuses by plan.
    pub plan: bool,
    /// The admin run state refuses by spending cap.
    pub spending_cap: bool,
    /// The admin run state refuses by quota.
    pub quota: bool,
    /// `computes.stop_reason`.
    pub stop_reason: Option<StopReason>,
    /// The organisation's `org_certificates` row is `issued` (cloud; true where there is no such row). A
    /// `CertificateUnavailable` stop reason beside an issued certificate is not a cause (the reconcile pass clears
    /// it).
    pub org_certificate_issued: bool,
}

impl RefusalCauses {
    /// Every refusal that holds, in the projection's order.
    pub fn holding(&self) -> impl Iterator<Item = StartRefusal> + '_ {
        StartRefusal::ORDER.into_iter().filter(|r| self.holds(*r))
    }

    const fn holds(&self, refusal: StartRefusal) -> bool {
        let reason = self.stop_reason;
        match refusal {
            StartRefusal::Deleted => self.deleted,
            StartRefusal::Plan => self.plan,
            StartRefusal::SpendingCap => self.spending_cap,
            StartRefusal::Quota => self.quota,
            StartRefusal::CrashLoop => matches!(reason, Some(StopReason::CrashLoop)),
            StartRefusal::CertificateUnavailable => {
                matches!(reason, Some(StopReason::CertificateUnavailable))
                    && !self.org_certificate_issued
            }
            StartRefusal::StoppedByUser => matches!(reason, Some(StopReason::Spec)),
        }
    }
}

/// The `start_refusal` column: the first cause that holds, or none.
#[must_use]
pub fn start_refusal(causes: &RefusalCauses) -> Option<StartRefusal> {
    causes.holding().next()
}

/// Which start path asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartPath {
    /// A query or session through the console, the statement API, a job or the CLI's platform path; a scheduled
    /// start; the router's `:wake`.
    OnDemand,
    /// A person's `:start` (the console's Start): runs the gate with its own causes (`Spec`, `CrashLoop`) left
    /// out, and only on a pass clears `stop_reason`.
    ManualStart,
}

/// The workload rule's input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WorkloadCheck {
    /// The compute's `workload` is set (today only `storage-meter`).
    pub has_workload: bool,
    /// The compute lives in the cell's operations workspace (read from the organization's `kind` at each start).
    pub in_operations_workspace: bool,
}

impl WorkloadCheck {
    /// A compute with a workload only in the operations workspace, and there only a compute with one.
    #[must_use]
    pub const fn allowed(self) -> bool {
        self.has_workload == self.in_operations_workspace
    }
}

/// A start the gate refused. A refused start changes nothing and takes no router counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GateRefusal {
    /// `KRISHIV_COMPUTE_STOPPED` with the first refusal word.
    Stopped(StartRefusal),
    /// `KRISHIV_COMPUTE_WORKLOAD_NOT_ALLOWED`.
    WorkloadNotAllowed,
    /// `KRISHIV_COMPUTE_START_FAILED` with `local_users_exhausted`: a `wake` or `statement` start within
    /// [`crate::start::USER_WAIT_HOLD`] of a start of the compute that timed out waiting for a user of
    /// `compute.local_users`, so a client's reconnect loop does not queue waits without end. Not a gate cause:
    /// [`crate::start`] checks it after the gate, and a person's `:start` is never held back.
    LocalUsersExhausted,
}

impl GateRefusal {
    /// The error class the caller answers with on every path (a job run fails with it, a statement answers it,
    /// the router gets `409`).
    #[must_use]
    pub const fn error_class(self) -> &'static str {
        match self {
            Self::Stopped(_) => KRISHIV_COMPUTE_STOPPED,
            Self::WorkloadNotAllowed => KRISHIV_COMPUTE_WORKLOAD_NOT_ALLOWED,
            Self::LocalUsersExhausted => KRISHIV_COMPUTE_START_FAILED,
        }
    }
}

impl fmt::Display for GateRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped(word) => write!(f, "{KRISHIV_COMPUTE_STOPPED}: {word}"),
            Self::WorkloadNotAllowed => f.write_str(KRISHIV_COMPUTE_WORKLOAD_NOT_ALLOWED),
            Self::LocalUsersExhausted => {
                write!(f, "{KRISHIV_COMPUTE_START_FAILED}: local_users_exhausted")
            }
        }
    }
}

impl std::error::Error for GateRefusal {}

/// What a passed gate asks the same transaction to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GatePass {
    /// Clear `stop_reason` (a `:start` past a person's stop or a crash loop; also any wakeable reason).
    pub clear_stop_reason: bool,
}

/// The start gate: one function for every start path. It evaluates the causes on every call.
///
/// The workload rule is checked first, then the refusals in the projection's order. A `:start` leaves out its own
/// causes, a person's stop and a crash loop, but never a missing certificate, which is no person's.
///
/// # Errors
///
/// [`GateRefusal`] while any cause holds.
pub fn start_gate(
    causes: &RefusalCauses,
    path: StartPath,
    workload: WorkloadCheck,
) -> Result<GatePass, GateRefusal> {
    if !workload.allowed() {
        return Err(GateRefusal::WorkloadNotAllowed);
    }
    let own = |r: &StartRefusal| {
        path == StartPath::ManualStart
            && matches!(r, StartRefusal::StoppedByUser | StartRefusal::CrashLoop)
    };
    if let Some(first) = causes.holding().find(|r| !own(r)) {
        return Err(GateRefusal::Stopped(first));
    }
    let clear_stop_reason = causes.stop_reason.is_some_and(|reason| match path {
        StartPath::ManualStart => true,
        StartPath::OnDemand => reason.is_wakeable() || reason == StopReason::CertificateUnavailable,
    });
    Ok(GatePass { clear_stop_reason })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK_WORKLOAD: WorkloadCheck = WorkloadCheck {
        has_workload: false,
        in_operations_workspace: false,
    };

    fn causes(stop_reason: Option<StopReason>) -> RefusalCauses {
        RefusalCauses {
            stop_reason,
            org_certificate_issued: true,
            ..RefusalCauses::default()
        }
    }

    #[test]
    fn the_first_cause_in_order_wins() {
        let all = RefusalCauses {
            deleted: true,
            plan: true,
            spending_cap: true,
            quota: true,
            stop_reason: Some(StopReason::Spec),
            org_certificate_issued: false,
        };
        assert_eq!(start_refusal(&all), Some(StartRefusal::Deleted));
        let held: Vec<_> = all.holding().collect();
        assert_eq!(
            held,
            [
                StartRefusal::Deleted,
                StartRefusal::Plan,
                StartRefusal::SpendingCap,
                StartRefusal::Quota,
                StartRefusal::StoppedByUser
            ]
        );
        let mut lifted = all;
        lifted.deleted = false;
        lifted.plan = false;
        assert_eq!(start_refusal(&lifted), Some(StartRefusal::SpendingCap));
        // Lifting one cause never clears the column while another holds.
        lifted.spending_cap = false;
        lifted.quota = false;
        assert_eq!(start_refusal(&lifted), Some(StartRefusal::StoppedByUser));
    }

    #[test]
    fn stop_reasons_that_refuse() {
        assert_eq!(start_refusal(&causes(None)), None);
        assert_eq!(
            start_refusal(&causes(Some(StopReason::Spec))),
            Some(StartRefusal::StoppedByUser)
        );
        assert_eq!(
            start_refusal(&causes(Some(StopReason::CrashLoop))),
            Some(StartRefusal::CrashLoop)
        );
        for wakeable in [
            StopReason::IdleStop,
            StopReason::Quota,
            StopReason::QueueEviction,
        ] {
            assert_eq!(start_refusal(&causes(Some(wakeable))), None, "{wakeable}");
        }
    }

    #[test]
    fn a_certificate_refuses_only_while_not_issued() {
        let mut c = causes(Some(StopReason::CertificateUnavailable));
        assert_eq!(start_refusal(&c), None);
        c.org_certificate_issued = false;
        assert_eq!(
            start_refusal(&c),
            Some(StartRefusal::CertificateUnavailable)
        );
        // A person's :start during the backoff is refused: the cause is no person's.
        assert_eq!(
            start_gate(&c, StartPath::ManualStart, OK_WORKLOAD),
            Err(GateRefusal::Stopped(StartRefusal::CertificateUnavailable))
        );
    }

    #[test]
    fn manual_start_leaves_out_its_own_causes() {
        for reason in [StopReason::Spec, StopReason::CrashLoop] {
            let c = causes(Some(reason));
            assert!(start_gate(&c, StartPath::OnDemand, OK_WORKLOAD).is_err());
            assert_eq!(
                start_gate(&c, StartPath::ManualStart, OK_WORKLOAD),
                Ok(GatePass {
                    clear_stop_reason: true
                })
            );
        }
        // An admin cause still refuses a :start, and the person's stop stays (nothing is cleared).
        let mut c = causes(Some(StopReason::Spec));
        c.quota = true;
        let refused = start_gate(&c, StartPath::ManualStart, OK_WORKLOAD);
        assert_eq!(refused, Err(GateRefusal::Stopped(StartRefusal::Quota)));
        assert_eq!(
            refused.map_err(GateRefusal::error_class),
            Err(KRISHIV_COMPUTE_STOPPED)
        );
    }

    #[test]
    fn on_demand_passes_wakeable_stops_and_clears_them() {
        for reason in [
            StopReason::IdleStop,
            StopReason::Quota,
            StopReason::QueueEviction,
        ] {
            assert_eq!(
                start_gate(&causes(Some(reason)), StartPath::OnDemand, OK_WORKLOAD),
                Ok(GatePass {
                    clear_stop_reason: true
                }),
                "{reason}"
            );
        }
        assert_eq!(
            start_gate(&causes(None), StartPath::OnDemand, OK_WORKLOAD),
            Ok(GatePass {
                clear_stop_reason: false
            })
        );
        // A stale CertificateUnavailable beside an issued certificate passes and is cleared.
        assert_eq!(
            start_gate(
                &causes(Some(StopReason::CertificateUnavailable)),
                StartPath::OnDemand,
                OK_WORKLOAD
            ),
            Ok(GatePass {
                clear_stop_reason: true
            })
        );
        // A deleted compute's Delete reason is refused by `deleted` first.
        let mut c = causes(Some(StopReason::Delete));
        c.deleted = true;
        assert_eq!(
            start_gate(&c, StartPath::ManualStart, OK_WORKLOAD),
            Err(GateRefusal::Stopped(StartRefusal::Deleted))
        );
    }

    #[test]
    fn the_workload_rule() {
        let rule = |has_workload, in_operations_workspace| WorkloadCheck {
            has_workload,
            in_operations_workspace,
        };
        assert!(rule(false, false).allowed());
        assert!(rule(true, true).allowed());
        assert!(!rule(true, false).allowed());
        assert!(!rule(false, true).allowed());
        let refused = start_gate(&causes(None), StartPath::OnDemand, rule(true, false));
        assert_eq!(refused, Err(GateRefusal::WorkloadNotAllowed));
        assert_eq!(
            refused.map_err(|e| (e.error_class(), e.to_string())),
            Err((
                KRISHIV_COMPUTE_WORKLOAD_NOT_ALLOWED,
                KRISHIV_COMPUTE_WORKLOAD_NOT_ALLOWED.to_owned()
            ))
        );
    }

    #[test]
    fn words_and_order() {
        let mut sorted = StartRefusal::ORDER;
        sorted.sort();
        assert_eq!(sorted, StartRefusal::ORDER);
        let words: Vec<_> = StartRefusal::ORDER.iter().map(|r| r.to_string()).collect();
        assert_eq!(
            words,
            [
                "deleted",
                "plan",
                "spending_cap",
                "quota",
                "crash_loop",
                "certificate_unavailable",
                "stopped_by_user"
            ]
        );
        assert_eq!(
            GateRefusal::Stopped(StartRefusal::Plan).to_string(),
            "KRISHIV_COMPUTE_STOPPED: plan"
        );
    }
}
