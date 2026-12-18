// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Journey tests of platform 0.2 on the shared test stack. Each journey is a file of numbered steps; each step is one
//! `#[ignore]`d test whose reason names the PR that makes it pass. A step that passes loses its `#[ignore]` in the PR that fixes it. README.md lists
//! the steps and how to run them.

mod common;
mod j14_scheduled_job;
mod j17_recover_and_branch;
mod j19_dashboards;
mod j20_kubernetes;
mod j23_automation;
mod jdev_projects_as_code;
