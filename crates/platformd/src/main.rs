// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd`: the platform binary. Composition only. `platformd serve` serves the platform ([`platformd::serve`]); `platformd
//! migrate` applies the store's migrations as their owner ([`platformd::migrate`]); `platformd init` (also `krishiv admin init`)
//! writes the install's identity and makes the setup link ([`platformd::init`]); `platformd admin root-key add <file>`
//! makes a root key's file ([`platformd::root_key`]); `platformd probe --ready` is the compose
//! healthcheck ([`platformd::probe`]); `platformd status --json [--form compose|binary]` prints I5's line
//! ([`platformd::status`]); with no argument it prints its version. `platformd setup --open | --print` is the single-binary
//! form's `krishiv setup` ([`platformd::setup`]). `platformd upgrade-check` lists the stored limits that wait for an admin
//! ([`platformd::upgrade_check`]). `platformd purge held | release` shows and releases what the trash purge's safety stop
//! holds ([`platformd::purge_release`]). `platformd doctor [--json]` checks the installation and changes
//! nothing ([`platformd::doctor`]).

use std::process::ExitCode;

use platformd::ext::Extensions;

#[tokio::main]
async fn main() -> ExitCode {
    platformd::run(Extensions::open()).await
}
