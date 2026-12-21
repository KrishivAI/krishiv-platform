// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The plan's side of the drain-and-replace upgrade: the rows of a [`Snapshot`] as the pure decision
//! ([`crate::replace`]) reads them, and the two members a step names. No I/O.
//!
//! The probe is always [`Probe::NotRun`] here: the test query runs in the pass ([`crate::pass`]) as the action the
//! `Test` step plans, and a failed one stops the new member, which the next plan reads as a failed attempt.

use uuid::Uuid;

use crate::claims::{MemberRow, Snapshot, StartCause};
use crate::member::MemberState;
use crate::replace::{self, Input, Probe, Seat, Step, Wanted};

/// What the decision came to for one snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Verdict {
    /// The next step.
    pub step: Step,
    /// The stale member that serves now, if any (the old member of a `Test`).
    pub old: Option<Uuid>,
}

impl Verdict {
    /// Whether a replace is under way or held: the old member keeps serving whatever its size.
    pub(crate) const fn replacing(&self) -> bool {
        !matches!(self.step, Step::Settled)
    }
}

/// The version both sides compare when the engine is not part of the decision.
const ANY: &str = "";

/// The decision for `s`, with the router on and the compute meant to run.
pub(crate) fn verdict(s: &Snapshot, router_on: bool, should_run: bool) -> Verdict {
    let engine = s.wanted_engine.as_deref();
    let wanted = Wanted {
        size: s.compute.size.clone(),
        engine_version: engine.unwrap_or(ANY).to_owned(),
    };
    let seats: Vec<Seat> = s
        .members
        .iter()
        .filter(|m| m.state.is_live())
        .map(|m| seat(m, engine))
        .collect();
    let old = seats
        .iter()
        .find(|m| {
            m.serves()
                && (m.size != wanted.size
                    || m.engine_version != Some(wanted.engine_version.clone()))
        })
        .map(|m| m.id);
    let step = replace::decide(
        &wanted,
        &seats,
        Input {
            router_on,
            should_run,
            probe: Probe::NotRun,
            attempt_failed: old.is_some_and(|old| attempt_failed(s, old)),
        },
    );
    Verdict { step, old }
}

fn seat(m: &MemberRow, engine: Option<&str>) -> Seat {
    // The version is written when the member launches. A member started beside has none until then, and it is the
    // wanted one: it was started for it.
    let version = match (&m.engine_version, engine) {
        (_, None) => Some(ANY.to_owned()),
        (None, Some(wanted)) if !m.accepts_new && m.state.is_starting() => Some(wanted.to_owned()),
        (version, Some(_)) => version.clone(),
    };
    Seat {
        id: m.id,
        state: m.state,
        accepts_new: m.accepts_new,
        size: m.size.clone(),
        engine_version: version,
        beside: m.start_cause == StartCause::Upgrade,
    }
}

/// Whether a member started beside the stale one `old` for the compute's wanted size has ended: the replace holds
/// until the person changes the compute again (another size, or a `:restart`, which stops and starts).
fn attempt_failed(s: &Snapshot, old: Uuid) -> bool {
    let Some(old) = s.members.iter().find(|m| m.id == old) else {
        return false;
    };
    s.members.iter().any(|m| {
        (m.state.is_final() || (m.state == MemberState::Draining && !m.accepts_new))
            && m.start_cause == StartCause::Upgrade
            && m.created_at > old.created_at
            && m.size == s.compute.size
            && m.engine_version
                .as_deref()
                .is_none_or(|v| s.wanted_engine.as_deref().is_none_or(|w| w == v))
    })
}
