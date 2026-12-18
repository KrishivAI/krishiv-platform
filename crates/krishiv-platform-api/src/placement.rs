// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where a job's run executes: the trait through which the scheduler asks for a
//! compute. The computes module answers it; `platformd` gives the one to the other, so neither crate depends on the
//! other (TA3.6).

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use krishiv_platform_types::ApiError;
use uuid::Uuid;

/// A run that needs a compute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementRequest {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The run.
    pub run_id: Uuid,
    /// The principal the run acts as: a compute it may not use is never the answer.
    pub run_as: Uuid,
    /// The job version's choice: `auto`, `shared:<name>` or `job:<size>`.
    pub compute: String,
}

/// Why no compute can take a run now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementWait {
    /// The workspace's or the team's quota is used up.
    Quota,
    /// No machine of the size is free.
    Machine,
    /// The shared compute's group for small jobs is full.
    SmallJobGroupFull,
}

/// The answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// The run executes here.
    On {
        /// The compute.
        compute_id: Uuid,
        /// The line of the placement table that chose it.
        rule: i16,
    },
    /// Not now; the scheduler asks again.
    Wait {
        /// Why.
        reason: PlacementWait,
        /// What holds it, as the run page shows it (a compute's or a team's name).
        holder: String,
    },
}

/// The future a [`ComputePlacement`] answers with.
pub type PlaceFuture<'a> = Pin<Box<dyn Future<Output = Result<Placement, ApiError>> + Send + 'a>>;

/// Chooses the compute of a run.
pub trait ComputePlacement: Send + Sync + 'static {
    /// The compute for `run`. It may be asked again for the same run (another copy claimed it, or the claim did not
    /// commit), so an implementation that makes a compute makes one per `run_id`.
    /// The copy claims and takes over nothing while it waits for the answer, so an implementation bounds its own time.
    ///
    /// # Errors
    /// The question could not be answered; the run is tried again on the next pass.
    fn place<'a>(&'a self, run: &'a PlacementRequest) -> PlaceFuture<'a>;
}

impl fmt::Debug for dyn ComputePlacement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ComputePlacement")
    }
}
