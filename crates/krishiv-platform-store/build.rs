// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `sqlx::migrate!()` embeds `migrations/` at compile time but does not tell Cargo to watch it, so a new or changed
//! migration file alone would leave a build with the old set (sqlx's documented fix, `sqlx migrate build-script`).

fn main() {
    println!("cargo:rerun-if-changed=migrations");
}
