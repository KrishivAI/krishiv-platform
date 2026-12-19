// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the `local` backend reads of a process from `/proc`, from [`krishiv_platform_backend_common::procfs`].

use krishiv_platform_backend_common::procfs as common;

use super::errors::shared;
use crate::backend::BackendError;

#[cfg(test)]
pub(super) use common::parse_stat;
pub(super) use common::{alive, boot_id, proc_stat, same_boot};

pub(super) fn still_running(pid: i32, start_ticks: u64) -> Result<bool, BackendError> {
    common::still_running(pid, start_ticks).map_err(shared)
}
