// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J28 Approvals: an agent proposes a change, a person reads what would run and approves or rejects it. The routes
//! (#202) and the page (#238) are on main. UAT-2 writes the bodies of these steps.

use super::common::{Step, pending};

#[test]
#[ignore = "UAT-2"]
fn s01_a_proposal_waits() -> Step {
    pending(
        "UAT-2",
        "an agent's call that needs approval files a proposal and changes nothing",
    )
}

#[test]
#[ignore = "UAT-2"]
fn s02_the_payload_is_whole() -> Step {
    pending(
        "UAT-2",
        "reading the proposal answers the exact arguments of the call",
    )
}

#[test]
#[ignore = "UAT-2"]
fn s03_a_service_identity_cannot_decide() -> Step {
    pending(
        "UAT-2",
        "an agent or service principal is refused when it accepts or rejects",
    )
}

#[test]
#[ignore = "UAT-2"]
fn s04_an_approval_applies_once() -> Step {
    pending(
        "UAT-2",
        "a person's approval runs the change once, and the audit log names the person and the agent",
    )
}

#[test]
#[ignore = "UAT-2"]
fn s05_a_rejection_changes_nothing() -> Step {
    pending(
        "UAT-2",
        "a rejected proposal changes nothing, and a later decision is refused",
    )
}

#[test]
#[ignore = "UAT-2"]
fn s06_the_console_decides() -> Step {
    pending(
        "UAT-2",
        "the console lists what waits, shows what would run and asks before it approves",
    )
}
