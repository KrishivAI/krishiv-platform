// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Member states and the transition function.
//!
//! One member is one process lifetime: `stopped` and `failed` are final for the row, and a start after a stop, a
//! crash restart or a re-admission after a Kueue suspension inserts a new member. The function here is pure; the
//! reconcile loop applies its result in one fenced transaction.

use std::fmt;
use std::str::FromStr;

use crate::ParseError;
use crate::compute_state::StopReason;

/// The state of one member (`compute_members.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemberState {
    /// Row written, backend asked, nothing granted yet (or, in the cloud, waiting for the organisation's
    /// certificate before the backend is asked).
    Pending,
    /// Kubernetes only: waiting for Kueue admission.
    Queued,
    /// Process or pod started, not yet ready.
    Starting,
    /// Serving; a running interval is open.
    Running,
    /// Engine drain: refuses new sessions, running work finishes within the grace period.
    Draining,
    /// No process; interval closed. Final for this row.
    Stopped,
    /// Crashed or did not start. Final for this row.
    Failed,
}

impl MemberState {
    /// Every state, in the spec's order.
    pub const ALL: [Self; 7] = [
        Self::Pending,
        Self::Queued,
        Self::Starting,
        Self::Running,
        Self::Draining,
        Self::Stopped,
        Self::Failed,
    ];

    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Queued => "queued",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Draining => "draining",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }

    /// `stopped` and `failed` are final: the row is never started again.
    #[must_use]
    pub const fn is_final(self) -> bool {
        matches!(self, Self::Stopped | Self::Failed)
    }

    /// A live member is one in any state but `stopped` and `failed`.
    #[must_use]
    pub const fn is_live(self) -> bool {
        !self.is_final()
    }

    /// Whether the member is on its way to `running` (it holds its compute's start slot, [`crate::start_queue`]).
    #[must_use]
    pub const fn is_starting(self) -> bool {
        matches!(self, Self::Pending | Self::Queued | Self::Starting)
    }
}

impl fmt::Display for MemberState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MemberState {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|state| state.as_str() == s)
            .ok_or_else(|| ParseError::new("member state", s))
    }
}

/// Why a Kubernetes queue suspended a `queued` member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SuspendReason {
    /// The queue's quota.
    Quota,
    /// The queue evicted the workload.
    QueueEviction,
}

/// What happened to a member: a backend answer, an observation, or the loop's own decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemberEvent {
    /// The backend accepted the start and the process or pod is starting.
    BackendAccepted,
    /// The backend accepted the start into a Kueue queue (Kubernetes only).
    BackendQueued,
    /// Kueue admitted the queued member.
    Admitted,
    /// Kueue suspended the queued member; a later admission is a new member.
    Suspended(SuspendReason),
    /// `/readyz` answered ok. `member_id_matches` is whether it reported this member's id: ready is never
    /// faked (K4), so a mismatch is not ready.
    Ready {
        /// The identity report named this member.
        member_id_matches: bool,
    },
    /// The start failed (the backend refused, or the process ended before it was ready).
    StartFailed,
    /// The start timeout (default 120 s) passed before ready.
    StartTimedOut,
    /// `local` with a user range: no member user was free within the start timeout.
    LocalUsersExhausted,
    /// Cloud: the organisation's certificate was pending for 10 minutes or its issue failed.
    CertificateUnavailable,
    /// The loop stops the member: idle timeout, a person's stop, delete, or the old member of an upgrade or
    /// resize. Nothing serves yet before `running`, so those states stop without a drain.
    Stop,
    /// The process died while running or draining.
    Crashed,
    /// The member ended by its log writer's loss (`local`): outside the crash count.
    WriterLost,
    /// The drain finished.
    Drained,
    /// An upgrade was called off: the draining member serves again.
    ResumeServing,
}

/// `compute_members.state_reason` words the transitions write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StateReason {
    /// Stopped by the loop (`MemberEvent::Stop` before running, or the end of a drain).
    Stopped,
    /// Suspended by the queue's quota.
    Quota,
    /// Evicted by the queue.
    QueueEviction,
    /// The start failed.
    StartFailed,
    /// The start timed out.
    StartTimeout,
    /// No local member user was free in time.
    LocalUsersExhausted,
    /// A pending member waits for a user of its own compute's being freed; not a transition's word.
    LocalUserFreeing,
    /// The organisation's certificate is unavailable (`KRISHIV_ROUTER_CERT_UNAVAILABLE`).
    RouterCertUnavailable,
    /// The process crashed.
    Crashed,
    /// The member ended by its log writer's loss (`sandboxes.md` "A writer gone").
    LogWriterLost,
}

impl StateReason {
    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Quota => "quota",
            Self::QueueEviction => "queue_eviction",
            Self::StartFailed => "start_failed",
            Self::StartTimeout => "start_timeout",
            Self::LocalUsersExhausted => "local_users_exhausted",
            Self::LocalUserFreeing => "local_user_freeing",
            Self::RouterCertUnavailable => "KRISHIV_ROUTER_CERT_UNAVAILABLE",
            Self::Crashed => "crashed",
            Self::LogWriterLost => "log_writer_lost",
        }
    }
}

/// What a transition does to the member's running interval (the billing record).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntervalEffect {
    /// Nothing.
    None,
    /// Open the member's interval (it became `running`).
    Open,
    /// Close the member's open interval (it left `running` or `draining` for a final state).
    Close,
}

/// A change to the compute row that the same transaction makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComputeEffect {
    /// Set `desired_state = stopped` with this `stop_reason` and recompute `start_refusal`.
    StopCompute(StopReason),
}

/// The result of applying an event: the new state and what else the fenced transaction writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Transition {
    /// The state after the event (equal to the state before for a repeat).
    pub to: MemberState,
    /// False when the event was a harmless repeat and nothing is written.
    pub changed: bool,
    /// The new `state_reason`, when the transition sets one.
    pub reason: Option<StateReason>,
    /// The new `accepts_new`, when the transition changes it.
    pub accepts_new: Option<bool>,
    /// What happens to the running interval.
    pub interval: IntervalEffect,
    /// A change to the compute row, if any.
    pub compute: Option<ComputeEffect>,
}

impl Transition {
    const fn moved(to: MemberState) -> Self {
        Self {
            to,
            changed: true,
            reason: None,
            accepts_new: None,
            interval: IntervalEffect::None,
            compute: None,
        }
    }

    const fn unchanged(at: MemberState) -> Self {
        Self {
            to: at,
            changed: false,
            reason: None,
            accepts_new: None,
            interval: IntervalEffect::None,
            compute: None,
        }
    }

    const fn reason(mut self, reason: StateReason) -> Self {
        self.reason = Some(reason);
        self
    }

    const fn accepts_new(mut self, accepts_new: bool) -> Self {
        self.accepts_new = Some(accepts_new);
        self
    }

    const fn interval(mut self, interval: IntervalEffect) -> Self {
        self.interval = interval;
        self
    }

    const fn compute(mut self, effect: ComputeEffect) -> Self {
        self.compute = Some(effect);
        self
    }
}

/// An event that the member's state does not allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InvalidTransition {
    /// The member's state.
    pub from: MemberState,
    /// The event refused.
    pub event: MemberEvent,
}

impl fmt::Display for InvalidTransition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.event {
            MemberEvent::Ready {
                member_id_matches: false,
            } => write!(
                f,
                "member in state {} answered /readyz with another member's id; not ready",
                self.from
            ),
            event => write!(
                f,
                "event {event:?} is not allowed in member state {}",
                self.from
            ),
        }
    }
}

impl std::error::Error for InvalidTransition {}

/// Applies `event` to a member in state `from`.
///
/// Repeats that can happen in a correct loop are `Ok` with `changed = false`: a stop of a member already
/// draining, stopped or failed, and a crash seen again for a member already failed. Anything else the table does
/// not allow is an [`InvalidTransition`], which the loop logs and drops (the next `observe` sees the truth).
///
/// # Errors
///
/// [`InvalidTransition`] when the state does not allow the event, including a `/readyz` answer that names
/// another member.
pub fn transition(from: MemberState, event: MemberEvent) -> Result<Transition, InvalidTransition> {
    use MemberEvent as E;
    use MemberState as S;

    let invalid = InvalidTransition { from, event };
    let next = match (from, event) {
        (S::Pending, E::BackendAccepted) | (S::Queued, E::Admitted) => {
            Transition::moved(S::Starting)
        }
        (S::Pending, E::BackendQueued) => Transition::moved(S::Queued),
        // A create or start the backend refused for good, or that never succeeded within the start timeout:
        // the member did not start, and the crash policy bounds the members after it.
        (S::Pending, E::StartFailed) => {
            Transition::moved(S::Failed).reason(StateReason::StartFailed)
        }
        (S::Pending, E::StartTimedOut) => {
            Transition::moved(S::Failed).reason(StateReason::StartTimeout)
        }
        (S::Pending, E::LocalUsersExhausted) => {
            Transition::moved(S::Failed).reason(StateReason::LocalUsersExhausted)
        }
        (S::Pending, E::CertificateUnavailable) => Transition::moved(S::Stopped)
            .reason(StateReason::RouterCertUnavailable)
            .compute(ComputeEffect::StopCompute(
                StopReason::CertificateUnavailable,
            )),
        (S::Queued, E::Suspended(why)) => Transition::moved(S::Stopped).reason(match why {
            SuspendReason::Quota => StateReason::Quota,
            SuspendReason::QueueEviction => StateReason::QueueEviction,
        }),
        (
            S::Starting,
            E::Ready {
                member_id_matches: true,
            },
        ) => Transition::moved(S::Running).interval(IntervalEffect::Open),
        (S::Starting, E::StartFailed | E::Crashed) => {
            Transition::moved(S::Failed).reason(StateReason::StartFailed)
        }
        (S::Starting, E::StartTimedOut) => {
            Transition::moved(S::Failed).reason(StateReason::StartTimeout)
        }
        // Nothing serves yet: stop without a drain, and no interval was opened.
        (S::Pending | S::Queued | S::Starting, E::Stop) => {
            Transition::moved(S::Stopped).reason(StateReason::Stopped)
        }
        (S::Running, E::Stop) => Transition::moved(S::Draining).accepts_new(false),
        (S::Running | S::Draining, E::Crashed) => Transition::moved(S::Failed)
            .reason(StateReason::Crashed)
            .interval(IntervalEffect::Close),
        // A writer's loss before ready opened no interval.
        (S::Starting, E::WriterLost) => {
            Transition::moved(S::Failed).reason(StateReason::LogWriterLost)
        }
        (S::Running | S::Draining, E::WriterLost) => Transition::moved(S::Failed)
            .reason(StateReason::LogWriterLost)
            .interval(IntervalEffect::Close),
        (S::Draining, E::Drained) => Transition::moved(S::Stopped)
            .reason(StateReason::Stopped)
            .interval(IntervalEffect::Close),
        (S::Draining, E::ResumeServing) => Transition::moved(S::Running).accepts_new(true),
        // Harmless repeats.
        (S::Draining | S::Stopped | S::Failed, E::Stop)
        | (S::Failed, E::Crashed | E::WriterLost) => Transition::unchanged(from),
        _ => return Err(invalid),
    };
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVENTS: [MemberEvent; 16] = [
        MemberEvent::BackendAccepted,
        MemberEvent::BackendQueued,
        MemberEvent::Admitted,
        MemberEvent::Suspended(SuspendReason::Quota),
        MemberEvent::Suspended(SuspendReason::QueueEviction),
        MemberEvent::Ready {
            member_id_matches: true,
        },
        MemberEvent::Ready {
            member_id_matches: false,
        },
        MemberEvent::StartFailed,
        MemberEvent::StartTimedOut,
        MemberEvent::LocalUsersExhausted,
        MemberEvent::CertificateUnavailable,
        MemberEvent::Stop,
        MemberEvent::Crashed,
        MemberEvent::WriterLost,
        MemberEvent::Drained,
        MemberEvent::ResumeServing,
    ];

    fn to(from: MemberState, event: MemberEvent) -> Option<MemberState> {
        transition(from, event).ok().map(|t| t.to)
    }

    #[test]
    fn words_round_trip() {
        for state in MemberState::ALL {
            assert_eq!(state.as_str().parse::<MemberState>(), Ok(state));
            assert_eq!(state.to_string(), state.as_str());
        }
        assert!("Running".parse::<MemberState>().is_err());
    }

    #[test]
    fn the_happy_path_opens_and_closes_one_interval() {
        let starting = transition(MemberState::Pending, MemberEvent::BackendAccepted);
        assert_eq!(starting.map(|t| t.to), Ok(MemberState::Starting));
        let running = transition(
            MemberState::Starting,
            MemberEvent::Ready {
                member_id_matches: true,
            },
        );
        assert_eq!(
            running.map(|t| (t.to, t.interval)),
            Ok((MemberState::Running, IntervalEffect::Open))
        );
        let draining = transition(MemberState::Running, MemberEvent::Stop);
        assert_eq!(
            draining.map(|t| (t.to, t.accepts_new, t.interval)),
            Ok((MemberState::Draining, Some(false), IntervalEffect::None))
        );
        let stopped = transition(MemberState::Draining, MemberEvent::Drained);
        assert_eq!(
            stopped.map(|t| (t.to, t.interval)),
            Ok((MemberState::Stopped, IntervalEffect::Close))
        );
    }

    #[test]
    fn the_kueue_path() {
        assert_eq!(
            to(MemberState::Pending, MemberEvent::BackendQueued),
            Some(MemberState::Queued)
        );
        assert_eq!(
            to(MemberState::Queued, MemberEvent::Admitted),
            Some(MemberState::Starting)
        );
        let suspended = transition(
            MemberState::Queued,
            MemberEvent::Suspended(SuspendReason::QueueEviction),
        );
        assert_eq!(
            suspended.map(|t| (t.to, t.reason, t.interval)),
            Ok((
                MemberState::Stopped,
                Some(StateReason::QueueEviction),
                IntervalEffect::None
            ))
        );
    }

    #[test]
    fn a_stop_before_running_has_no_drain_and_no_interval() {
        for from in [
            MemberState::Pending,
            MemberState::Queued,
            MemberState::Starting,
        ] {
            let t = transition(from, MemberEvent::Stop);
            assert_eq!(
                t.map(|t| (t.to, t.interval)),
                Ok((MemberState::Stopped, IntervalEffect::None)),
                "{from}"
            );
        }
    }

    #[test]
    fn ready_with_another_members_id_is_not_ready() {
        let err = transition(
            MemberState::Starting,
            MemberEvent::Ready {
                member_id_matches: false,
            },
        );
        assert!(matches!(
            err,
            Err(InvalidTransition {
                from: MemberState::Starting,
                ..
            })
        ));
        if let Err(e) = err {
            assert!(e.to_string().contains("another member's id"));
        }
    }

    #[test]
    fn start_failures_name_their_reason() {
        let failed = |e| transition(MemberState::Starting, e).map(|t| (t.to, t.reason));
        assert_eq!(
            failed(MemberEvent::StartFailed),
            Ok((MemberState::Failed, Some(StateReason::StartFailed)))
        );
        assert_eq!(
            failed(MemberEvent::Crashed),
            Ok((MemberState::Failed, Some(StateReason::StartFailed)))
        );
        assert_eq!(
            failed(MemberEvent::StartTimedOut),
            Ok((MemberState::Failed, Some(StateReason::StartTimeout)))
        );
        let pending = |e| transition(MemberState::Pending, e).map(|t| (t.to, t.reason, t.interval));
        assert_eq!(
            pending(MemberEvent::StartFailed),
            Ok((
                MemberState::Failed,
                Some(StateReason::StartFailed),
                IntervalEffect::None
            ))
        );
        assert_eq!(
            pending(MemberEvent::StartTimedOut),
            Ok((
                MemberState::Failed,
                Some(StateReason::StartTimeout),
                IntervalEffect::None
            ))
        );
        let users = transition(MemberState::Pending, MemberEvent::LocalUsersExhausted);
        assert_eq!(
            users.map(|t| (t.to, t.reason)),
            Ok((MemberState::Failed, Some(StateReason::LocalUsersExhausted)))
        );
    }

    #[test]
    fn certificate_unavailable_stops_the_compute_too() {
        let t = transition(MemberState::Pending, MemberEvent::CertificateUnavailable);
        assert_eq!(
            t.map(|t| (t.to, t.reason, t.compute)),
            Ok((
                MemberState::Stopped,
                Some(StateReason::RouterCertUnavailable),
                Some(ComputeEffect::StopCompute(
                    StopReason::CertificateUnavailable
                ))
            ))
        );
        assert_eq!(
            StateReason::RouterCertUnavailable.as_str(),
            "KRISHIV_ROUTER_CERT_UNAVAILABLE"
        );
        // Only a pending member waits for the certificate.
        assert_eq!(
            to(MemberState::Starting, MemberEvent::CertificateUnavailable),
            None
        );
    }

    #[test]
    fn a_crash_closes_the_interval_and_resume_reopens_new_sessions() {
        for from in [MemberState::Running, MemberState::Draining] {
            let t = transition(from, MemberEvent::Crashed);
            assert_eq!(
                t.map(|t| (t.to, t.interval)),
                Ok((MemberState::Failed, IntervalEffect::Close))
            );
        }
        let resumed = transition(MemberState::Draining, MemberEvent::ResumeServing);
        assert_eq!(
            resumed.map(|t| (t.to, t.accepts_new, t.interval)),
            Ok((MemberState::Running, Some(true), IntervalEffect::None))
        );
    }

    #[test]
    fn a_writer_loss_fails_the_member_with_its_own_reason_and_closes_only_an_opened_interval() {
        let lost =
            |from| transition(from, MemberEvent::WriterLost).map(|t| (t.to, t.reason, t.interval));
        let reason = Some(StateReason::LogWriterLost);
        assert_eq!(
            lost(MemberState::Starting),
            Ok((MemberState::Failed, reason, IntervalEffect::None))
        );
        for from in [MemberState::Running, MemberState::Draining] {
            assert_eq!(
                lost(from),
                Ok((MemberState::Failed, reason, IntervalEffect::Close)),
                "{from}"
            );
        }
        assert_eq!(StateReason::LogWriterLost.as_str(), "log_writer_lost");
        assert!(transition(MemberState::Pending, MemberEvent::WriterLost).is_err());
    }

    #[test]
    fn final_states_never_move() {
        for from in [MemberState::Stopped, MemberState::Failed] {
            for event in EVENTS {
                if let Ok(t) = transition(from, event) {
                    assert!(!t.changed, "{from} {event:?}");
                    assert_eq!(t.to, from);
                }
            }
        }
    }

    #[test]
    fn repeats_change_nothing() {
        let repeats = [
            (MemberState::Draining, MemberEvent::Stop),
            (MemberState::Stopped, MemberEvent::Stop),
            (MemberState::Failed, MemberEvent::Stop),
            (MemberState::Failed, MemberEvent::Crashed),
            (MemberState::Failed, MemberEvent::WriterLost),
        ];
        for (from, event) in repeats {
            let t = transition(from, event);
            assert_eq!(
                t.map(|t| (t.to, t.changed)),
                Ok((from, false)),
                "{from} {event:?}"
            );
        }
    }

    #[test]
    fn every_pair_is_decided_and_each_change_follows_the_diagram() {
        // The diagram as (from, to) edges; every changed transition must be one of them.
        use MemberState as S;
        let edges = [
            (S::Pending, S::Starting),
            (S::Pending, S::Queued),
            (S::Pending, S::Stopped),
            (S::Pending, S::Failed),
            (S::Queued, S::Starting),
            (S::Queued, S::Stopped),
            (S::Starting, S::Running),
            (S::Starting, S::Failed),
            (S::Starting, S::Stopped),
            (S::Running, S::Draining),
            (S::Running, S::Failed),
            (S::Draining, S::Stopped),
            (S::Draining, S::Running),
            (S::Draining, S::Failed),
        ];
        let mut seen = Vec::new();
        for from in MemberState::ALL {
            for event in EVENTS {
                match transition(from, event) {
                    Ok(t) if t.changed => {
                        assert!(
                            edges.contains(&(from, t.to)),
                            "{from} -> {} by {event:?}",
                            t.to
                        );
                        if !seen.contains(&(from, t.to)) {
                            seen.push((from, t.to));
                        }
                    }
                    Ok(t) => assert_eq!(t.to, from),
                    Err(e) => assert_eq!((e.from, e.event), (from, event)),
                }
            }
        }
        assert_eq!(
            seen.len(),
            edges.len(),
            "every edge of the diagram is reachable"
        );
    }
}
