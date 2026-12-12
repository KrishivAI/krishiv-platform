// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The compute's state, for the page and for the router.
//!
//! One function maps the live members plus the compute row to a pair (page state, router state). The first
//! matching row of the spec's table wins; [`derive()`] returns the row number with the pair so tests and events can
//! name it.

use std::fmt;
use std::str::FromStr;

use crate::ParseError;
use crate::member::MemberState;

/// `computes.desired_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesiredState {
    /// A start was asked or the compute is always on.
    Running,
    /// Stopped by a person, the idle timer, a crash loop, the queue or a missing certificate.
    Stopped,
}

impl DesiredState {
    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
        }
    }
}

impl FromStr for DesiredState {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "running" => Ok(Self::Running),
            "stopped" => Ok(Self::Stopped),
            other => Err(ParseError::new("desired state", other)),
        }
    }
}

/// `computes.stop_reason`: why the compute's `desired_state` is `stopped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopReason {
    /// A person or the API.
    Spec,
    /// The idle timer.
    IdleStop,
    /// Three crash restarts in 10 minutes.
    CrashLoop,
    /// Cloud: the organisation's certificate is in backoff.
    CertificateUnavailable,
    /// Kubernetes: suspended for the queue's quota.
    Quota,
    /// Kubernetes: evicted by the queue.
    QueueEviction,
    /// The compute is being deleted.
    Delete,
}

impl StopReason {
    /// Every reason, in the spec's column order.
    pub const ALL: [Self; 7] = [
        Self::Spec,
        Self::IdleStop,
        Self::CrashLoop,
        Self::CertificateUnavailable,
        Self::Quota,
        Self::QueueEviction,
        Self::Delete,
    ];

    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Spec => "Spec",
            Self::IdleStop => "IdleStop",
            Self::CrashLoop => "CrashLoop",
            Self::CertificateUnavailable => "CertificateUnavailable",
            Self::Quota => "Quota",
            Self::QueueEviction => "QueueEviction",
            Self::Delete => "Delete",
        }
    }

    /// Whether a router wake, a scheduled start or another start path may start the compute again without a
    /// person's `:start`. Idle stops and a Kubernetes suspension are wakeable (the cluster made them, not a
    /// person); a person's stop, a crash loop, a missing certificate and a delete are not.
    #[must_use]
    pub const fn is_wakeable(self) -> bool {
        matches!(self, Self::IdleStop | Self::Quota | Self::QueueEviction)
    }
}

impl fmt::Display for StopReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StopReason {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|reason| reason.as_str() == s)
            .ok_or_else(|| ParseError::new("stop reason", s))
    }
}

/// The state the console shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageState {
    /// Deleted, with nothing left running: the compute is gone from the page.
    Gone,
    /// Members drain (after a delete or a stop).
    Stopping,
    /// An upgrade or resize: a new member beside the serving one.
    Upgrading,
    /// Serving.
    Running,
    /// A start is under way.
    Starting,
    /// Waiting for Kueue admission.
    Queued,
    /// The last member failed and a restart is due.
    FailedRestarting,
    /// Failed with no restart coming (a crash loop, or no restart due).
    Failed,
    /// Nothing runs.
    Stopped,
}

/// The state the router reads from the address table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouterState {
    /// The compute is deleted: refuse.
    Deleted,
    /// Forward to the serving member.
    Running,
    /// Hold the connection: a member is coming.
    Starting,
    /// Nothing is coming: wake (if the refusal allows) or refuse.
    Stopped,
}

impl RouterState {
    /// The wire word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deleted => "deleted",
            Self::Running => "running",
            Self::Starting => "starting",
            Self::Stopped => "stopped",
        }
    }
}

/// One live member.1 reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LiveMember {
    /// The member's state; final states are ignored by [`derive()`].
    pub state: MemberState,
    /// `compute_members.accepts_new`.
    pub accepts_new: bool,
}

/// The newest member that ended, when no member is live (rows 7 and 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LastEnded {
    /// The compute never had a member, or the last one stopped.
    NotFailed,
    /// The last member failed. `restart_due` is the crash policy's answer; the caller sets it false once the
    /// compute is stopped with `CrashLoop`.
    Failed {
        /// A crash restart is scheduled.
        restart_due: bool,
    },
}

/// The compute row and its members.1 reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeView<'a> {
    /// `computes.deleted_at` is set.
    pub deleted: bool,
    /// `computes.desired_state`.
    pub desired: DesiredState,
    /// `computes.stop_reason`.
    pub stop_reason: Option<StopReason>,
    /// The compute's members; those in a final state are skipped.
    pub members: &'a [LiveMember],
    /// The newest ended member, read when no member is live.
    pub last_ended: LastEnded,
}

/// The pair maps a compute to, with the row of the table that matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ComputeState {
    /// The console's state.
    pub page: PageState,
    /// The router's state.
    pub router: RouterState,
    /// The table's row, 1 to 10; 0 for live members that no row describes (see [`derive()`]).
    pub row: u8,
}

const fn state(page: PageState, router: RouterState, row: u8) -> ComputeState {
    ComputeState { page, router, row }
}

/// Maps a compute to its (page state, router state) pair (the first matching row wins).
///
/// Row 0 *(not in the spec's table)*: live members that rows 2 to 6 do not describe — a member that does not
/// accept new sessions and is not draining, with no serving member beside it (a replacement whose old member
/// ended before the switch). The switch to it is coming, so the router holds: (`starting`, `starting`).
#[must_use]
pub fn derive(view: &ComputeView<'_>) -> ComputeState {
    use MemberState as S;
    use PageState as P;
    use RouterState as R;

    let live = || view.members.iter().filter(|m| m.state.is_live());
    let any = |f: &dyn Fn(&LiveMember) -> bool| live().any(f);
    let serving = |m: &LiveMember| m.state == S::Running && m.accepts_new;

    if view.deleted {
        let page = if live().next().is_some() {
            P::Stopping
        } else {
            P::Gone
        };
        return state(page, R::Deleted, 1);
    }
    if any(&serving) {
        // Row 2: exactly one serving member, beside another member draining or starting.
        let one_serving = live().filter(|m| serving(m)).count() == 1;
        let other = live().any(|m| !serving(m) && matches!(m.state, S::Draining | S::Starting));
        if one_serving && other {
            return state(P::Upgrading, R::Running, 2);
        }
        return state(P::Running, R::Running, 3);
    }
    if any(&|m| matches!(m.state, S::Starting | S::Pending) && m.accepts_new) {
        return state(P::Starting, R::Starting, 4);
    }
    if any(&|m| m.state == S::Queued) {
        return state(P::Queued, R::Starting, 5);
    }
    if live().next().is_some() {
        if live().all(|m| m.state == S::Draining) {
            return state(P::Stopping, R::Stopped, 6);
        }
        return state(P::Starting, R::Starting, 0);
    }
    match view.last_ended {
        LastEnded::Failed { restart_due: true } => {
            return state(P::FailedRestarting, R::Starting, 7);
        }
        LastEnded::Failed { restart_due: false } => return state(P::Failed, R::Stopped, 8),
        LastEnded::NotFailed => {}
    }
    if view.desired == DesiredState::Stopped && view.stop_reason == Some(StopReason::CrashLoop) {
        return state(P::Failed, R::Stopped, 8);
    }
    if view.desired == DesiredState::Running {
        return state(P::Starting, R::Starting, 9);
    }
    state(P::Stopped, R::Stopped, 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn m(state: MemberState, accepts_new: bool) -> LiveMember {
        LiveMember { state, accepts_new }
    }

    fn view(members: &[LiveMember]) -> ComputeView<'_> {
        ComputeView {
            deleted: false,
            desired: DesiredState::Running,
            stop_reason: None,
            members,
            last_ended: LastEnded::NotFailed,
        }
    }

    fn row(v: &ComputeView<'_>) -> (PageState, RouterState, u8) {
        let s = derive(v);
        (s.page, s.router, s.row)
    }

    use MemberState as S;
    use PageState as P;
    use RouterState as R;

    #[test]
    fn row_1_deleted() {
        let members = [m(S::Draining, false)];
        let mut v = view(&members);
        v.deleted = true;
        assert_eq!(row(&v), (P::Stopping, R::Deleted, 1));
        let ended = [m(S::Stopped, false)];
        let mut v = view(&ended);
        v.deleted = true;
        assert_eq!(row(&v), (P::Gone, R::Deleted, 1));
    }

    #[test]
    fn rows_2_and_3_serving() {
        assert_eq!(
            row(&view(&[m(S::Running, true)])),
            (P::Running, R::Running, 3)
        );
        let upgrade = [m(S::Running, true), m(S::Starting, false)];
        assert_eq!(row(&view(&upgrade)), (P::Upgrading, R::Running, 2));
        let switched = [m(S::Draining, false), m(S::Running, true)];
        assert_eq!(row(&view(&switched)), (P::Upgrading, R::Running, 2));
        // A pending replacement is not yet "starting": row 3, as the table reads.
        let pending_new = [m(S::Running, true), m(S::Pending, false)];
        assert_eq!(row(&view(&pending_new)), (P::Running, R::Running, 3));
        // Ended members are not live.
        let with_history = [
            m(S::Running, true),
            m(S::Failed, false),
            m(S::Stopped, false),
        ];
        assert_eq!(row(&view(&with_history)), (P::Running, R::Running, 3));
    }

    #[test]
    fn row_4_starting_with_drains() {
        assert_eq!(
            row(&view(&[m(S::Pending, true)])),
            (P::Starting, R::Starting, 4)
        );
        let restart = [
            m(S::Starting, true),
            m(S::Draining, false),
            m(S::Draining, false),
        ];
        assert_eq!(row(&view(&restart)), (P::Starting, R::Starting, 4));
    }

    #[test]
    fn row_5_queued() {
        assert_eq!(
            row(&view(&[m(S::Queued, true)])),
            (P::Queued, R::Starting, 5)
        );
    }

    #[test]
    fn row_6_only_draining() {
        let members = [m(S::Draining, false)];
        let mut v = view(&members);
        v.desired = DesiredState::Stopped;
        v.stop_reason = Some(StopReason::IdleStop);
        assert_eq!(row(&v), (P::Stopping, R::Stopped, 6));
    }

    #[test]
    fn rows_7_and_8_failed() {
        let mut v = view(&[]);
        v.last_ended = LastEnded::Failed { restart_due: true };
        assert_eq!(row(&v), (P::FailedRestarting, R::Starting, 7));
        v.last_ended = LastEnded::Failed { restart_due: false };
        assert_eq!(row(&v), (P::Failed, R::Stopped, 8));
        let mut v = view(&[]);
        v.desired = DesiredState::Stopped;
        v.stop_reason = Some(StopReason::CrashLoop);
        assert_eq!(row(&v), (P::Failed, R::Stopped, 8));
    }

    #[test]
    fn rows_9_and_10_nothing_live() {
        assert_eq!(row(&view(&[])), (P::Starting, R::Starting, 9));
        let ended = [m(S::Stopped, false)];
        let mut v = view(&ended);
        v.desired = DesiredState::Stopped;
        v.stop_reason = Some(StopReason::Spec);
        assert_eq!(row(&v), (P::Stopped, R::Stopped, 10));
    }

    #[test]
    fn row_0_a_replacement_alone() {
        assert_eq!(
            row(&view(&[m(S::Starting, false)])),
            (P::Starting, R::Starting, 0)
        );
        assert_eq!(
            row(&view(&[m(S::Running, false)])),
            (P::Starting, R::Starting, 0)
        );
    }

    /// Every combination of up to two live members (each state, each `accepts_new`), each `desired_state`,
    /// stop reason and last-ended value, deleted or not: the function always answers, a deleted compute is
    /// always `deleted` to the router, a compute with a serving member always routes, and a router `starting`
    /// never comes with nothing live unless a start is due.
    #[test]
    fn every_combination() {
        let mut members = vec![Vec::new()];
        for a in MemberState::ALL {
            for an in [false, true] {
                members.push(vec![m(a, an)]);
                for b in MemberState::ALL {
                    for bn in [false, true] {
                        members.push(vec![m(a, an), m(b, bn)]);
                    }
                }
            }
        }
        let reasons: Vec<Option<StopReason>> = std::iter::once(None)
            .chain(StopReason::ALL.into_iter().map(Some))
            .collect();
        let ended = [
            LastEnded::NotFailed,
            LastEnded::Failed { restart_due: false },
            LastEnded::Failed { restart_due: true },
        ];
        let mut count = 0_usize;
        for ms in &members {
            for deleted in [false, true] {
                for desired in [DesiredState::Running, DesiredState::Stopped] {
                    for &stop_reason in &reasons {
                        for last_ended in ended {
                            let v = ComputeView {
                                deleted,
                                desired,
                                stop_reason,
                                members: ms,
                                last_ended,
                            };
                            let s = derive(&v);
                            count += 1;
                            assert!(s.row <= 10);
                            let live = ms.iter().any(|x| x.state.is_live());
                            let serving = ms.iter().any(|x| x.state == S::Running && x.accepts_new);
                            if deleted {
                                assert_eq!(s.router, R::Deleted, "{v:?}");
                                continue;
                            }
                            assert_ne!(s.router, R::Deleted, "{v:?}");
                            if serving {
                                assert_eq!(s.router, R::Running, "{v:?}");
                            }
                            if s.router == R::Running {
                                assert!(serving, "{v:?}");
                            }
                            if !live && s.router == R::Starting {
                                let restart = last_ended == LastEnded::Failed { restart_due: true };
                                let asked = desired == DesiredState::Running
                                    && last_ended == LastEnded::NotFailed;
                                assert!(restart || asked, "{v:?}");
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(count, members.len() * 2 * 2 * reasons.len() * ended.len());
    }

    #[test]
    fn words() {
        for reason in StopReason::ALL {
            assert_eq!(reason.as_str().parse::<StopReason>(), Ok(reason));
            assert_eq!(reason.to_string(), reason.as_str());
        }
        assert_eq!("running".parse::<DesiredState>(), Ok(DesiredState::Running));
        assert_eq!(
            DesiredState::Stopped.as_str().parse::<DesiredState>(),
            Ok(DesiredState::Stopped)
        );
        assert!("idle".parse::<DesiredState>().is_err());
        assert!("idle_stop".parse::<StopReason>().is_err());
        let wakeable: Vec<_> = StopReason::ALL
            .into_iter()
            .filter(|r| r.is_wakeable())
            .collect();
        assert_eq!(
            wakeable,
            [
                StopReason::IdleStop,
                StopReason::Quota,
                StopReason::QueueEviction
            ]
        );
    }
}
