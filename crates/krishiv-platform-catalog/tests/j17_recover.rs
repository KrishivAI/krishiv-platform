// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Journey J17 "Recover and copy", its recover half (0.2 bundle C1, topic T4 PR CR-1; the copy half is C2's). Where
//! each step is tested:
//! 1. the soft drops: `trash.rs`, and over Iceberg REST `iceberg_store.rs` (who dropped it, the period);
//! 2. "Recently deleted", 3. `:undrop` with its grants, rights, name rules and limits and the grants routes over a
//!    securable in the trash, 4. `:purge` with its rights, its safety stop and the one lock order:
//!    `crates/platformd/tests/trash_routes.rs`, over the composed routes; a purge of the subtree and a half-done one:
//!    `trash.rs`;
//! 5. the records and events of `:undrop` and `:purge`: `trash_routes.rs`; those of the drops are the ignored test
//!    below;
//! 6. the sweeper's period and margin: `trash.rs`, and with the grants `crates/platformd/tests/trash.rs`.

/// Step 5, the drops: one audit record each (`object.drop`, `schema.drop`) with the caller, the securable and the
/// tree's counts, and in the same transaction one outbox event per root (`object.dropped`). A refused drop writes no
/// event.
#[test]
#[ignore = "C1 draft: the Iceberg drops write no audit record and no event yet (iceberg/routes.rs, \"Not here yet\")"]
fn j17_5_drops_are_audited_and_evented() -> Result<(), Box<dyn std::error::Error>> {
    Err("C1 not built yet: audit records and events of drops".into())
}
