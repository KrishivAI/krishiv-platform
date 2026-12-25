// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sandboxes.

use krishiv_platform_types::{PlatformId as _, SandboxId};

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[("list_sandboxes", &[0, 1])],
    query: |_, _| None,
    body: |_, _| None,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("get_sandbox", [404, 404, 404, 200]),
    ("list_sandboxes", [200, 200, 404, 200]),
    ("stop_sandbox", [404, 404, 404, 202]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World) -> TestResult {
    // An ended sandbox of the admin's: who may not see it is told it is not there.
    let sandbox = w
        .plant(
            "INSERT INTO sandboxes (org_id, workspace_id, id, profile, owner_principal_id, requested_by, \
             cpu_millis, memory_bytes, disk_bytes, network_policy, state, lease_until, hard_limit_at) \
             VALUES ($1, $2, gen_random_uuid(), 'session', $3, \
             '{\"kind\": \"notebook\", \"session\": \"walk\"}', 1000, 1, 1, '{}', 'destroyed', now(), now()) \
             RETURNING id",
        )
        .await?;
    w.name("sandbox", SandboxId::from_uuid(sandbox));
    Ok(())
}
