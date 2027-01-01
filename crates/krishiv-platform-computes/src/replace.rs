// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The drain-and-replace upgrade as a pure decision: from the compute's wanted member and its live members, the
//! next step (spec `computes.md` 7.2). No I/O; the pass (a later slice) applies the step in a fenced transaction and
//! asks again, so a `platformd` restart between steps only repeats a decision the rows still give.
//!
//! The steps, in order, for a compute whose serving member is not the wanted one (another size or engine version):
//!
//! 1. [`Step::StartBeside`]: a new member starts with `accepts_new = false` while the old one serves.
//! 2. [`Step::Test`]: once it runs, the platform's own test query; the caller reports it as a [`Probe`].
//! 3. [`Step::Switch`]: a passed test swaps `accepts_new` between the two in one fenced transaction; a failed one
//!    is [`Step::Abandon`]ed (the new member is stopped, nothing else changes).
//! 4. [`Step::AwaitDrain`]: the old member drains with the compute's grace, then ends like any member.
//! 5. [`Step::ResumeOld`]: the new member ended while the old one still drains: the old one serves again.
//!
//! Only a compute with a serving member replaces; a first start, and every compute while the router is off, take
//! the stop-then-start path ([`Mode::StopStart`]), as before.

use krishiv_platform_types::AdminTrust;
use uuid::Uuid;

use crate::member::MemberState;

/// How a change of size or engine is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Stop the old member, then start the new one (`progress.mode = stop_start`).
    StopStart,
    /// Start beside, switch, drain (`progress.mode = replace`).
    Replace,
}

impl Mode {
    /// The word the operation's progress carries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StopStart => "stop_start",
            Self::Replace => "replace",
        }
    }
}

/// The mode a change takes: replace needs the router (it switches by the address table) and a member that serves.
#[must_use]
pub fn mode(router_on: bool, members: &[Seat]) -> Mode {
    if router_on && members.iter().any(Seat::serves) {
        Mode::Replace
    } else {
        Mode::StopStart
    }
}

/// What a member must be to be the wanted one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    /// The compute's size.
    pub size: String,
    /// The engine version the compute's setting resolves to now.
    pub engine_version: String,
    /// The least program certificates its engine must take; `None` asks for none.
    pub admin_trust: Option<AdminTrust>,
}

/// One member as the decision sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seat {
    /// `id`.
    pub id: Uuid,
    /// `state`.
    pub state: MemberState,
    /// `accepts_new`.
    pub accepts_new: bool,
    /// The size it runs at.
    pub size: String,
    /// The engine version it runs; `None` before it reported one.
    pub engine_version: Option<String>,
    /// The program certificates its engine takes; `None` before the manager certificate.
    pub admin_trust: Option<AdminTrust>,
    /// It was started beside a serving member (cause `upgrade`): the only kind the decision ends on its own.
    pub beside: bool,
}

impl Seat {
    /// A running member that takes new sessions.
    #[must_use]
    pub fn serves(&self) -> bool {
        self.state == MemberState::Running && self.accepts_new
    }

    /// Whether it is what the compute wants. A greater trust than the wanted one is no reason to replace it: a
    /// `platformd` that went back a release keeps the newer members, as long as it knows their recorded word.
    pub(crate) fn is_wanted(&self, wanted: &Wanted) -> bool {
        self.size == wanted.size
            && self.engine_version.as_deref() == Some(wanted.engine_version.as_str())
            && self.admin_trust >= wanted.admin_trust
    }
}

/// The platform's test query against the new member (`SELECT 1` and a catalog list).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Probe {
    /// Not run yet for this member.
    NotRun,
    /// Both answered.
    Passed,
    /// One did not, or the member did not answer in time.
    Failed,
}

/// What the decision reads besides the members.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Input {
    /// The router is on (its table carries `accepts_new`).
    pub router_on: bool,
    /// The compute should run and is not deleted.
    pub should_run: bool,
    /// The test of the beside member, if there is one.
    pub probe: Probe,
    /// An attempt for this wanted member already failed (a member beside ended before it served, or its test
    /// failed): no second attempt until the wanted member changes, or the loop would start one every pass.
    pub attempt_failed: bool,
}

/// Why a replace does not go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Hold {
    /// An earlier attempt for this wanted member failed.
    AttemptFailed,
}

/// The next step of a replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Step {
    /// Nothing to replace (or not this path's: a stop-then-start compute, a stopped one).
    Settled,
    /// Insert the wanted member with `accepts_new = false` (cause `upgrade`).
    StartBeside,
    /// The beside member is on its way to running: ask again next pass.
    AwaitStart,
    /// The beside member runs: run the test query.
    Test {
        /// The new member.
        member: Uuid,
    },
    /// The test failed: stop the new member without a drain and record a failed upgrade on the compute.
    Abandon {
        /// The new member.
        member: Uuid,
    },
    /// One fenced transaction: `accepts_new` true on `new`, false on `old`, both interval cuts as an overlap
    /// (billed once), one router table version.
    Switch {
        /// The member that serves from now.
        new: Uuid,
        /// The member that drains.
        old: Uuid,
    },
    /// The old member drains within its grace; nothing to do but observe.
    AwaitDrain,
    /// The new member ended while the old one drains: the old one takes sessions again (`ResumeServing`, then
    /// `accepts_new = true`), and the failed attempt is recorded.
    ResumeOld {
        /// The draining member.
        old: Uuid,
    },
    /// A replace is due but held.
    Hold(Hold),
}

/// The next step for a compute with `members`, in the order the rows were created (oldest first).
#[must_use]
pub fn decide(wanted: &Wanted, members: &[Seat], input: Input) -> Step {
    if !input.router_on || !input.should_run {
        return Step::Settled;
    }
    let live = || members.iter().filter(|m| m.state.is_live());
    let stale_serving = live().find(|m| m.serves() && !m.is_wanted(wanted));
    let beside =
        live().find(|m| m.is_wanted(wanted) && !m.accepts_new && m.state != MemberState::Draining);
    let wanted_serving = live().any(|m| m.serves() && m.is_wanted(wanted));
    let draining_old = live().find(|m| m.state == MemberState::Draining && !m.is_wanted(wanted));

    // A member started beside for a target that is not the wanted one any more (the size or the engine changed
    // again before the switch), and one left running with nothing serving to replace (the old member failed): it
    // takes no session and nothing else would end it, so it stops now.
    let superseded = live().find(|m| {
        m.beside && !m.accepts_new && m.state != MemberState::Draining && !m.is_wanted(wanted)
    });
    if let Some(m) = superseded {
        return Step::Abandon { member: m.id };
    }
    if stale_serving.is_none()
        && draining_old.is_none()
        && !wanted_serving
        && let Some(m) = beside.filter(|m| m.beside)
    {
        return Step::Abandon { member: m.id };
    }

    let Some(old) = stale_serving else {
        // Nothing stale serves: either settled, an old member is draining behind a switch, or the switch's new
        // member is gone and the old one is to serve again.
        return match draining_old {
            Some(_) if wanted_serving || beside.is_some() => Step::AwaitDrain,
            Some(old) => Step::ResumeOld { old: old.id },
            None => Step::Settled,
        };
    };
    match beside {
        None if input.attempt_failed => Step::Hold(Hold::AttemptFailed),
        None => Step::StartBeside,
        Some(new) if new.state.is_starting() => Step::AwaitStart,
        Some(new) => match input.probe {
            Probe::NotRun => Step::Test { member: new.id },
            Probe::Failed => Step::Abandon { member: new.id },
            Probe::Passed => Step::Switch {
                new: new.id,
                old: old.id,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn wanted() -> Wanted {
        Wanted {
            size: "M".to_owned(),
            engine_version: "2.0".to_owned(),
            admin_trust: None,
        }
    }

    fn seat(n: u128, state: MemberState, accepts_new: bool, size: &str, version: &str) -> Seat {
        Seat {
            id: id(n),
            state,
            accepts_new,
            size: size.to_owned(),
            engine_version: Some(version.to_owned()),
            admin_trust: None,
            beside: !accepts_new && state != MemberState::Draining,
        }
    }

    fn old(state: MemberState, accepts_new: bool) -> Seat {
        seat(1, state, accepts_new, "S", "1.0")
    }

    fn new(state: MemberState, accepts_new: bool) -> Seat {
        seat(2, state, accepts_new, "M", "2.0")
    }

    fn input(probe: Probe) -> Input {
        Input {
            router_on: true,
            should_run: true,
            probe,
            attempt_failed: false,
        }
    }

    use MemberState::{Draining, Failed, Pending, Running, Starting, Stopped};

    #[test]
    fn a_serving_member_of_another_size_or_engine_starts_a_member_beside() {
        let members = [old(Running, true)];
        assert_eq!(
            decide(&wanted(), &members, input(Probe::NotRun)),
            Step::StartBeside
        );
        let other_engine = [seat(1, Running, true, "M", "1.0")];
        assert_eq!(
            decide(&wanted(), &other_engine, input(Probe::NotRun)),
            Step::StartBeside
        );
        let unreported = [Seat {
            engine_version: None,
            ..old(Running, true)
        }];
        assert_eq!(
            decide(&wanted(), &unreported, input(Probe::NotRun)),
            Step::StartBeside
        );
    }

    #[test]
    fn a_member_is_replaced_for_a_lesser_trust_and_never_for_a_greater_one() {
        use AdminTrust::{Both, Manager};
        for (has, wants, replaced) in [
            (None, Some(Both), true),
            (Some(Both), Some(Manager), true),
            (Some(Both), Some(Both), false),
            (Some(Manager), Some(Both), false),
            (Some(Both), None, false),
        ] {
            let wanted = Wanted {
                admin_trust: wants,
                ..wanted()
            };
            let members = [Seat {
                admin_trust: has,
                ..new(Running, true)
            }];
            let step = decide(&wanted, &members, input(Probe::NotRun));
            assert_eq!(step == Step::StartBeside, replaced, "{has:?} {wants:?}");
        }
    }

    #[test]
    fn the_wanted_member_serving_alone_is_settled() {
        let members = [new(Running, true)];
        assert_eq!(
            decide(&wanted(), &members, input(Probe::NotRun)),
            Step::Settled
        );
        assert_eq!(decide(&wanted(), &[], input(Probe::NotRun)), Step::Settled);
    }

    #[test]
    fn the_beside_member_is_awaited_until_it_runs_then_tested() {
        for state in [Pending, Starting, MemberState::Queued] {
            let members = [old(Running, true), new(state, false)];
            assert_eq!(
                decide(&wanted(), &members, input(Probe::NotRun)),
                Step::AwaitStart,
                "{state}"
            );
        }
        let members = [old(Running, true), new(Running, false)];
        assert_eq!(
            decide(&wanted(), &members, input(Probe::NotRun)),
            Step::Test { member: id(2) }
        );
    }

    #[test]
    fn a_failed_test_abandons_the_new_member_and_a_passed_one_switches() {
        let members = [old(Running, true), new(Running, false)];
        assert_eq!(
            decide(&wanted(), &members, input(Probe::Failed)),
            Step::Abandon { member: id(2) }
        );
        assert_eq!(
            decide(&wanted(), &members, input(Probe::Passed)),
            Step::Switch {
                new: id(2),
                old: id(1)
            }
        );
    }

    #[test]
    fn after_the_switch_the_old_member_drains_and_nothing_else_is_decided() {
        let members = [old(Draining, false), new(Running, true)];
        assert_eq!(
            decide(&wanted(), &members, input(Probe::Passed)),
            Step::AwaitDrain
        );
        // Its end is the reconciler's: the replace is then settled.
        let ended = [old(Stopped, false), new(Running, true)];
        assert_eq!(
            decide(&wanted(), &ended, input(Probe::Passed)),
            Step::Settled
        );
    }

    #[test]
    fn a_beside_member_for_a_superseded_target_is_stopped_before_a_new_one_starts() {
        // V2 runs beside V1; the wanted engine is V3 now.
        let members = [old(Running, true), seat(2, Running, false, "M", "9.0")];
        assert_eq!(
            decide(&wanted(), &members, input(Probe::NotRun)),
            Step::Abandon { member: id(2) }
        );
    }

    #[test]
    fn a_beside_member_left_with_nothing_to_replace_is_stopped() {
        // The serving member failed: the ordinary start follows, and the member beside would take no session.
        let members = [new(Running, false)];
        assert_eq!(
            decide(&wanted(), &members, input(Probe::NotRun)),
            Step::Abandon { member: id(2) }
        );
        // A member that serves, or an old one draining behind a switch, is left alone.
        let draining = [old(Draining, false), new(Running, false)];
        assert_eq!(
            decide(&wanted(), &draining, input(Probe::NotRun)),
            Step::AwaitDrain
        );
    }

    #[test]
    fn a_new_member_lost_in_drain_gives_the_old_one_its_sessions_back() {
        for gone in [Failed, Stopped] {
            let members = [old(Draining, false), new(gone, false)];
            assert_eq!(
                decide(&wanted(), &members, input(Probe::Passed)),
                Step::ResumeOld { old: id(1) },
                "{gone}"
            );
        }
        // Not while the new one still runs or starts.
        let starting = [old(Draining, false), new(Starting, false)];
        assert_eq!(
            decide(&wanted(), &starting, input(Probe::Passed)),
            Step::AwaitDrain
        );
    }

    #[test]
    fn a_failed_attempt_is_not_started_again_until_the_wanted_member_changes() {
        let members = [old(Running, true)];
        let held = Input {
            attempt_failed: true,
            ..input(Probe::NotRun)
        };
        assert_eq!(
            decide(&wanted(), &members, held),
            Step::Hold(Hold::AttemptFailed)
        );
        // A beside member that ended is not live: with the failure recorded, the pass holds.
        let ended = [old(Running, true), new(Failed, false)];
        assert_eq!(
            decide(&wanted(), &ended, held),
            Step::Hold(Hold::AttemptFailed)
        );
    }

    #[test]
    fn restart_points_repeat_the_decision_the_rows_give() {
        // platformd restarts between any two steps: the rows alone name the step, so the same rows, the same step.
        let rows = [old(Running, true), new(Running, false)];
        let first = decide(&wanted(), &rows, input(Probe::Passed));
        assert_eq!(first, decide(&wanted(), &rows, input(Probe::Passed)));
        // The test is run again when its result was lost with the restart.
        assert_eq!(
            decide(&wanted(), &rows, input(Probe::NotRun)),
            Step::Test { member: id(2) }
        );
    }

    #[test]
    fn the_router_off_a_stopped_compute_and_a_first_start_do_not_replace() {
        let members = [old(Running, true)];
        let off = Input {
            router_on: false,
            ..input(Probe::NotRun)
        };
        assert_eq!(decide(&wanted(), &members, off), Step::Settled);
        let stopped = Input {
            should_run: false,
            ..input(Probe::NotRun)
        };
        assert_eq!(decide(&wanted(), &members, stopped), Step::Settled);
        assert_eq!(mode(true, &members), Mode::Replace);
        assert_eq!(mode(false, &members), Mode::StopStart);
        assert_eq!(mode(true, &[]), Mode::StopStart);
        assert_eq!(mode(true, &[old(Starting, false)]), Mode::StopStart);
        assert_eq!(Mode::Replace.as_str(), "replace");
        assert_eq!(Mode::StopStart.as_str(), "stop_start");
    }
}
