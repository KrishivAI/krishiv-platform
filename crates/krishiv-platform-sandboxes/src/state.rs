// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The state machine of a sandbox: which event is taken in which state, and where it leads.

use krishiv_platform_api::sandboxes::{SandboxState, StopReason};

/// Something that happened to a sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Event {
    /// No backend may run it, or a limit is reached. Nothing was made.
    Refused,
    /// The backend has made it and gave its reference.
    Accepted,
    /// The backend could not make it, or it did not get ready in time. Something may have been made.
    StartFailed,
    /// Its agent answers.
    Ready,
    /// Its code ended by itself, or the backend no longer has it.
    Ended,
    /// The platform ends it.
    Stop(StopReason),
    /// The backend says that nothing of it is left.
    Destroyed,
}

/// The event is not one for this state. The row has changed since it was read, or the caller has a bug: nothing is
/// written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{event:?} is not taken in the state `{}`", word(*.state))]
pub struct NotTaken {
    /// The state.
    pub state: SandboxState,
    /// The event.
    pub event: Event,
}

/// The state `event` leads to from `state`.
///
/// # Errors
/// [`NotTaken`] for an event the state does not take. A final state takes none.
pub const fn next(state: SandboxState, event: Event) -> Result<SandboxState, NotTaken> {
    use SandboxState as S;
    Ok(match (state, event) {
        (S::Requested, Event::Refused) => S::Refused,
        (S::Requested, Event::Accepted) => S::Starting,
        // From `Requested` too: a create that failed may have left half an object, which `Failed` destroys.
        (S::Requested | S::Starting, Event::StartFailed) => S::Failed,
        (S::Starting, Event::Ready) => S::Running,
        // A short task can end before anybody saw it ready.
        (S::Starting | S::Running, Event::Ended)
        | (S::Requested | S::Starting | S::Running, Event::Stop(_)) => S::Stopping,
        (S::Stopping | S::Failed, Event::Destroyed) => S::Destroyed,
        _ => return Err(NotTaken { state, event }),
    })
}

/// The word of a state in `sandboxes.state`.
#[must_use]
pub const fn word(state: SandboxState) -> &'static str {
    match state {
        SandboxState::Requested => "requested",
        SandboxState::Starting => "starting",
        SandboxState::Running => "running",
        SandboxState::Stopping => "stopping",
        SandboxState::Destroyed => "destroyed",
        SandboxState::Refused => "refused",
        SandboxState::Failed => "failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SandboxState as S;

    const STATES: [S; 7] = [
        S::Requested,
        S::Starting,
        S::Running,
        S::Stopping,
        S::Destroyed,
        S::Refused,
        S::Failed,
    ];
    const EVENTS: [Event; 7] = [
        Event::Refused,
        Event::Accepted,
        Event::StartFailed,
        Event::Ready,
        Event::Ended,
        Event::Stop(StopReason::Lease),
        Event::Destroyed,
    ];

    /// The whole table: what is not here is refused.
    #[test]
    fn every_pair_of_state_and_event_is_decided() {
        let taken = [
            (S::Requested, Event::Refused, S::Refused),
            (S::Requested, Event::Accepted, S::Starting),
            (S::Requested, Event::StartFailed, S::Failed),
            (S::Requested, Event::Stop(StopReason::Lease), S::Stopping),
            (S::Starting, Event::StartFailed, S::Failed),
            (S::Starting, Event::Ready, S::Running),
            (S::Starting, Event::Ended, S::Stopping),
            (S::Starting, Event::Stop(StopReason::Lease), S::Stopping),
            (S::Running, Event::Ended, S::Stopping),
            (S::Running, Event::Stop(StopReason::Lease), S::Stopping),
            (S::Stopping, Event::Destroyed, S::Destroyed),
            (S::Failed, Event::Destroyed, S::Destroyed),
        ];
        for state in STATES {
            for event in EVENTS {
                let expected = taken
                    .iter()
                    .find(|(s, e, _)| (*s, *e) == (state, event))
                    .map(|(_, _, to)| *to)
                    .ok_or(NotTaken { state, event });
                assert_eq!(next(state, event), expected, "{state:?} {event:?}");
            }
        }
    }

    #[test]
    fn a_final_state_takes_nothing_and_every_other_one_can_end() {
        for state in STATES {
            let taken = EVENTS.iter().filter(|e| next(state, **e).is_ok()).count();
            assert_eq!(taken == 0, state.is_final(), "{state:?}");
        }
    }
}
