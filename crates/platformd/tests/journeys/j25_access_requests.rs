// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J25 Access requests: a person who is refused asks for access, and someone with MANAGE approves or declines. The
//! pages are on main and nothing links to them while the server has no requests.

use super::common::{Step, pending};

#[test]
#[ignore = "ACC-S"]
fn s01_a_person_asks_for_access() -> Step {
    pending(
        "ACC-S",
        "a person who sees a table but may not read it asks for SELECT with a message",
    )
}

#[test]
#[ignore = "ACC-S"]
fn s02_asking_again_keeps_the_request() -> Step {
    pending(
        "ACC-S",
        "asking again while the request is open changes it and keeps its id",
    )
}

#[test]
#[ignore = "ACC-S"]
fn s03_an_approval_grants() -> Step {
    pending(
        "ACC-S",
        "someone with MANAGE approves, and the person can then read the table",
    )
}

#[test]
#[ignore = "ACC-S"]
fn s04_a_decline_grants_nothing() -> Step {
    pending(
        "ACC-S",
        "a declined request grants nothing, and a second decision is a conflict",
    )
}

#[test]
#[ignore = "ACC-S"]
fn s05_the_console_offers_and_lists_requests() -> Step {
    pending(
        "ACC-S",
        "a refused page offers the request, and the list shows it to both people",
    )
}
