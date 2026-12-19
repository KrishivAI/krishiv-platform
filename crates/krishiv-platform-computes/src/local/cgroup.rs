// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `local` backend's delegated cgroups: `m-<member>` for a member, `w-<member>` for its log writer
//! (`compute-service.md` "Local backend", "Isolation between members"; CS15). The rules and the code are
//! [`krishiv_platform_backend_common::cgroup`]'s, which the sandbox backend shares; here are the names, the member
//! id and the backend's own error.
//!
//! The daemon uses the cgroup a pid is in to tell whether a process is the member's (a foreign process in a stale
//! pid file is neither adopted nor signalled). The engine's query-memory limit
//! (`KRISHIV_CONNECT_QUERY_MEMORY_BYTES`, half the RAM) sits below `memory.max` for the page cache; the engine's
//! own RSS is therefore not the member's whole footprint. Whether member code can leave its cgroup depends on its
//! user: [`super::users`]. "The log writer's own cgroup" is in the shared module's doc.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use krishiv_platform_backend_common::cgroup as common;
use uuid::Uuid;

use super::errors::shared;
use crate::backend::{BackendError, MemberId};

pub(super) use common::{MOVE_FAILED, failed_move};

/// The prefixes of this backend's cgroups. On disk since the first install: never changed.
const NAMES: common::Names = common::Names {
    object: "m-",
    writer: "w-",
};

/// The delegated subtree the members' cgroups (or, [`Cgroups::writers`], their log writers' cgroups) are made in.
#[derive(Debug, Clone)]
pub(super) struct Cgroups(common::Cgroups);

impl Cgroups {
    pub(super) fn open(root: &Path, install: Uuid) -> Result<Self, BackendError> {
        common::Cgroups::open(root, install, NAMES)
            .map(Self)
            .map_err(shared)
    }

    /// The members' log writers' cgroups at the same level.
    pub(super) fn writers(&self) -> Self {
        Self(self.0.writers())
    }

    pub(super) fn path(&self, m: MemberId) -> PathBuf {
        self.0.path(m.0)
    }

    pub(super) fn prepare(
        &self,
        m: MemberId,
        memory_bytes: u64,
        cpu_millis: u32,
    ) -> Result<(), BackendError> {
        self.0
            .prepare(m.0, memory_bytes, cpu_millis)
            .map_err(shared)
    }

    pub(super) fn prepare_writer(&self, m: MemberId) -> Result<(), BackendError> {
        self.0.prepare_writer(m.0).map_err(shared)
    }

    pub(super) fn command<A: AsRef<OsStr>>(
        &self,
        m: MemberId,
        binary: &Path,
        args: &[A],
    ) -> Command {
        self.0.command(m.0, binary, args)
    }

    pub(super) fn contains(&self, m: MemberId, pid: i32) -> Result<bool, BackendError> {
        self.0.contains(m.0, pid).map_err(shared)
    }

    pub(super) fn kill(&self, m: MemberId) -> Result<(), BackendError> {
        self.0.kill(m.0).map_err(shared)
    }

    pub(super) fn populated(&self, m: MemberId) -> Result<bool, BackendError> {
        self.0.populated(m.0).map_err(shared)
    }

    pub(super) async fn kill_and_wait(
        &self,
        m: MemberId,
        limit: Duration,
    ) -> Result<bool, BackendError> {
        self.0.kill_and_wait(m.0, limit).await.map_err(shared)
    }

    pub(super) fn kill_and_wait_blocking(
        &self,
        m: MemberId,
        limit: Duration,
    ) -> Result<bool, BackendError> {
        self.0.kill_and_wait_blocking(m.0, limit).map_err(shared)
    }

    pub(super) fn remove(&self, m: MemberId) -> Result<(), BackendError> {
        self.0.remove(m.0).map_err(shared)
    }

    /// The members that have a cgroup of this kind at this install's level.
    pub(super) fn members(&self) -> Result<Vec<MemberId>, BackendError> {
        let ids = self.0.ids().map_err(shared)?;
        Ok(ids.into_iter().map(MemberId).collect())
    }
}
