// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What is due on a sandbox at a moment: which limit has passed, and when its metered time ended. Pure arithmetic on
//! times, so every case is a line in a test.

use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::sandboxes::{LEASE, SandboxState, StopReason};

use crate::state::Event;

/// How long a cold start may take until the agent answers.
pub const START_LIMIT: Duration = Duration::from_secs(30);

/// The times of a sandbox's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Times {
    /// Its state.
    pub state: SandboxState,
    /// When it reached this state.
    pub state_since: Timestamp,
    /// Until when its caller wants it.
    pub lease_until: Timestamp,
    /// When something last used it.
    pub last_activity_at: Timestamp,
    /// How long it may be idle; `None`: no limit.
    pub idle_limit: Option<Duration>,
    /// When it ends whatever happens.
    pub hard_limit_at: Timestamp,
    /// Whether the hard limit is the caller's own deadline and not the profile's.
    pub deadline: bool,
}

/// The event that is due at `now`, if any. `manager_since` is when this manager started: while `platformd` was down
/// nobody could keep a lease, so a lease is never taken as lapsed before one whole period after that.
///
/// When several limits have passed, the hard one is named: it holds also without the manager, so it is what ended the
/// code.
#[must_use]
pub fn due(t: &Times, manager_since: Timestamp, now: Timestamp) -> Option<Event> {
    if !matches!(
        t.state,
        SandboxState::Requested | SandboxState::Starting | SandboxState::Running
    ) {
        return None;
    }
    if now >= t.hard_limit_at {
        return Some(hard_stop(t.deadline));
    }
    if now >= t.lease_until.max(after(manager_since, LEASE)) {
        return Some(Event::Stop(StopReason::Lease));
    }
    match t.state {
        SandboxState::Starting if now >= after(t.state_since, START_LIMIT) => {
            Some(Event::StartFailed)
        }
        SandboxState::Running
            if t.idle_limit
                .is_some_and(|limit| now >= after(t.last_activity_at, limit)) =>
        {
            Some(Event::Stop(StopReason::Idle))
        }
        _ => None,
    }
}

/// The stop of a sandbox at its hard limit: `deadline` says whether that is the caller's own deadline.
#[must_use]
pub const fn hard_stop(deadline: bool) -> Event {
    Event::Stop(if deadline {
        StopReason::Deadline
    } else {
        StopReason::Lifetime
    })
}

/// When the metered time ended: the backend's own record, kept between the start and now (its clock may differ from
/// ours), or now when it has none.
#[must_use]
pub fn metered_end(
    started_at: Timestamp,
    recorded: Option<Timestamp>,
    now: Timestamp,
) -> Timestamp {
    // `min` before `max`: an interval never ends before it starts, also when our own clock went back.
    recorded.unwrap_or(now).min(now).max(started_at)
}

/// `t + d`, or the end of time.
fn after(t: Timestamp, d: Duration) -> Timestamp {
    t.checked_add(d).unwrap_or(Timestamp::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use SandboxState as S;

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap_or_default()
    }

    /// A running sandbox at second 0: kept until 120, idle after 600, over at 1,000. The manager is an old one.
    fn running() -> Times {
        Times {
            state: S::Running,
            state_since: at(0),
            lease_until: at(120),
            last_activity_at: at(0),
            idle_limit: Some(Duration::from_secs(600)),
            hard_limit_at: at(1_000),
            deadline: false,
        }
    }

    const OLD: i64 = -100_000;

    #[test]
    fn a_lease_lapses_at_its_end_and_not_before() {
        let lapsed = Some(Event::Stop(StopReason::Lease));
        for state in [S::Requested, S::Running] {
            let t = Times { state, ..running() };
            assert_eq!(due(&t, at(OLD), at(119)), None);
            assert_eq!(due(&t, at(OLD), at(120)), lapsed);
        }
    }

    #[test]
    fn a_restarted_manager_gives_every_lease_one_period() {
        let t = running();
        // The lease ended at 120, while platformd was down; it came back at 300.
        assert_eq!(due(&t, at(300), at(300)), None);
        assert_eq!(due(&t, at(300), at(419)), None);
        assert_eq!(
            due(&t, at(300), at(420)),
            Some(Event::Stop(StopReason::Lease))
        );
        // The grace is the lease's only: the hard limit passed all the same.
        assert_eq!(
            due(&t, at(1_000), at(1_000)),
            Some(Event::Stop(StopReason::Lifetime))
        );
    }

    #[test]
    fn a_hard_limit_says_whose_it_was() {
        let t = Times {
            lease_until: at(5_000),
            last_activity_at: at(999),
            ..running()
        };
        assert_eq!(due(&t, at(OLD), at(999)), None);
        assert_eq!(
            due(&t, at(OLD), at(1_000)),
            Some(Event::Stop(StopReason::Lifetime))
        );
        let t = Times {
            deadline: true,
            ..t
        };
        assert_eq!(
            due(&t, at(OLD), at(1_000)),
            Some(Event::Stop(StopReason::Deadline))
        );
    }

    #[test]
    fn only_a_running_sandbox_is_idle_and_only_a_starting_one_is_late() {
        let kept = Times {
            lease_until: at(5_000),
            ..running()
        };
        assert_eq!(due(&kept, at(OLD), at(599)), None);
        assert_eq!(
            due(&kept, at(OLD), at(600)),
            Some(Event::Stop(StopReason::Idle))
        );
        let unlimited = Times {
            idle_limit: None,
            ..kept
        };
        assert_eq!(due(&unlimited, at(OLD), at(600)), None);
        let starting = Times {
            state: S::Starting,
            ..kept
        };
        assert_eq!(due(&starting, at(OLD), at(29)), None);
        assert_eq!(due(&starting, at(OLD), at(30)), Some(Event::StartFailed));
    }

    #[test]
    fn nothing_is_due_on_a_sandbox_that_is_ending() {
        for state in [S::Stopping, S::Destroyed, S::Refused, S::Failed] {
            let t = Times { state, ..running() };
            assert_eq!(due(&t, at(OLD), at(1_000_000)), None, "{state:?}");
        }
    }

    #[test]
    fn metered_time_ends_where_the_backend_says_within_start_and_now() {
        let end = |recorded: Option<i64>| metered_end(at(100), recorded.map(at), at(200));
        assert_eq!(end(Some(150)), at(150));
        assert_eq!(end(None), at(200));
        assert_eq!(end(Some(250)), at(200));
        assert_eq!(end(Some(50)), at(100));
        assert_eq!(metered_end(at(100), None, at(90)), at(100));
    }
}
