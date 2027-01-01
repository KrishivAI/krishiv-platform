// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Journey tests of platform 0.2 on the shared test stack. Each journey is a file of numbered steps; each step is one
//! `#[ignore]`d test whose reason names the PR that makes it pass. A step that passes loses its `#[ignore]` in the PR that fixes it. README.md lists
//! the steps and how to run them.

mod common;
mod j13_notebook;
mod j14_scheduled_job;
mod j15_data_in;
mod j16_governed_access;
mod j17_recover_and_branch;
mod j18_cost_control;
mod j19_dashboards;
mod j20_kubernetes;
mod j21_operate;
mod j22_agents_as_users;
mod j23_automation;
mod j24_table_from_a_file;
mod j25_access_requests;
mod j26_changed_outside_a_project;
mod j27_backups;
mod j28_approvals;
mod jadmin_admin_area;
mod jdev_projects_as_code;
