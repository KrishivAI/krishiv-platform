// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The states of a run and of a task attempt, and the moves between them.
//!
//! The text form of each value is what the `jobs_core` tables store. The tables have no CHECK on these columns
//!, so [`RunState::parse`] and its siblings answer
//! `None` for a value a newer copy wrote, and the reader shows it as unknown instead of failing.

use serde::{Deserialize, Serialize};

macro_rules! text_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            /// Every value this release writes, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The stored text of every value of [`Self::ALL`], in its order.
            pub const TEXTS: &'static [&'static str] = &[$($text),+];

            /// The stored text.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }

            /// The value of a stored text; `None` for a value this release does not know.
            #[must_use]
            pub fn parse(text: &str) -> Option<Self> {
                match text {
                    $($text => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

text_enum! {
    /// A run's state.
    RunState {
        /// Inserted; Dispatch has not claimed it.
        Queued => "queued",
        /// Claimed, held back: always with a [`WaitReason`] and a holder.
        Waiting => "waiting",
        /// At least one attempt is running or ready.
        Running => "running",
        /// A cancel was asked while attempts run.
        Cancelling => "cancelling",
        /// Every task ended `succeeded` or `excluded`.
        Succeeded => "succeeded",
        /// A task failed with no retry left.
        Failed => "failed",
        /// Cancelled by a person, a token or the overlap policy `replace`.
        Cancelled => "cancelled",
        /// The run's timeout passed.
        TimedOut => "timed_out",
        /// Never started: the overlap policy `skip` found a run of the job active.
        Skipped => "skipped",
    }
}

impl RunState {
    /// Whether no move leaves this state except a repair (`skipped` is never repaired).
    #[must_use]
    pub const fn is_final(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::TimedOut | Self::Skipped
        )
    }

    /// Whether the state table allows the move from `self` to `to`. A repair is the one move out of a final state
    /// (`{succeeded, failed, cancelled, timed_out} -> queued`).
    #[must_use]
    pub const fn can_move_to(self, to: Self) -> bool {
        use RunState::{
            Cancelled, Cancelling, Failed, Queued, Running, Skipped, Succeeded, TimedOut, Waiting,
        };
        matches!(
            (self, to),
            (Queued, Waiting | Running | Skipped | Cancelled)
                | (Waiting, Running | Cancelled)
                | (Running, Cancelling | Succeeded | Failed | TimedOut)
                | (Cancelling, Cancelled)
                | (Succeeded | Failed | Cancelled | TimedOut, Queued)
        )
    }
}

text_enum! {
    /// A task attempt's state.
    AttemptState {
        /// Inserted; its upstreams are final, it waits for Dispatch (and for its backoff, `not_before`).
        Pending => "pending",
        /// Held back, with a [`WaitReason`].
        Waiting => "waiting",
        /// Leased by a copy and executing.
        Running => "running",
        /// Ended well.
        Succeeded => "succeeded",
        /// Ended with an error class; a retry may follow.
        Failed => "failed",
        /// Cancelled with its run.
        Cancelled => "cancelled",
        /// The task's timeout passed.
        TimedOut => "timed_out",
        /// An upstream task failed, so this one never ran.
        UpstreamFailed => "upstream_failed",
        /// The branch not taken, or `run_if` false.
        Excluded => "excluded",
        /// Its lease lapsed with no recorded statement outcome; the next attempt does not use a retry.
        Lost => "lost",
    }
}

impl AttemptState {
    /// Whether the attempt has ended.
    #[must_use]
    pub const fn is_final(self) -> bool {
        !matches!(self, Self::Pending | Self::Waiting | Self::Running)
    }

    /// Whether the state table allows the move from `self` to `to`.
    #[must_use]
    pub const fn can_move_to(self, to: Self) -> bool {
        use AttemptState::{
            Cancelled, Excluded, Failed, Lost, Pending, Running, Succeeded, TimedOut,
            UpstreamFailed, Waiting,
        };
        matches!(
            (self, to),
            (
                Pending,
                Waiting | Running | Cancelled | UpstreamFailed | Excluded
            ) | (Waiting, Pending | Running | Cancelled)
                | (Running, Succeeded | Failed | Cancelled | TimedOut | Lost)
        )
    }
}

text_enum! {
    /// Why a run or an attempt waits.
    WaitReason {
        /// The workspace's or team's quota is used up.
        Quota => "quota",
        /// No machine of the size is free.
        Machine => "machine",
        /// The job's overlap policy `queue` holds it behind an active run.
        Overlap => "overlap",
        /// The workspace's cap of running attempts is reached.
        Concurrency => "concurrency",
        /// The shared compute's `small_jobs` group is full.
        SmallJobGroupFull => "small_job_group_full",
        /// The compute may not be started (a stop, the plan, a cap, a right).
        ComputeRefused => "compute_refused",
        /// An upstream task has not ended.
        Upstream => "upstream",
        /// An approval gate (phase 4).
        Approval => "approval",
        /// The compute does not answer (the Reaper's mark).
        ComputeUnreachable => "compute_unreachable",
    }
}

text_enum! {
    /// What started a run.
    TriggerKind {
        /// A cron trigger's fire.
        Cron => "cron",
        /// `POST …/jobs/{job}:run`.
        Manual => "manual",
        /// A `job_finished` trigger.
        JobFinished => "job_finished",
        /// A `file_arrived` trigger.
        FileArrived => "file_arrived",
        /// A step of a backfill.
        Backfill => "backfill",
    }
}

text_enum! {
    /// The task kinds of this bundle. A later release adds notebook and Rust; a kind with no executor registered is
    /// refused when a job is saved.
    TaskKind {
        /// SQL statements over Spark Connect on the run's compute, one session per attempt.
        Sql => "sql",
        /// A Python file in a sandbox of profile `task` (in this bundle if it fits).
        Python => "python",
        /// An expression the control plane decides; tasks after it branch on the result with `when`. No executor.
        Condition => "condition",
        /// Batch loads from a connection into tables.
        Ingest => "ingest",
        /// A run of another job of the workspace, which the task waits for ([`crate::run_job_task`]).
        RunJob => "run_job",
        /// A nested task run once per item of a list.
        ForEach => "for_each",
        /// A command of a container image, pinned by digest, in a sandbox of profile `task`.
        Container => "container",
        /// A pipeline's run, carried out by the pipelines module ([`crate::outside_task`]). Only a job that a pipeline
        /// manages has one.
        PipelineRefresh => "pipeline_refresh",
        /// A dbt project of a volume, run by dbt in a sandbox of profile `task` ([`crate::dbt`]).
        Dbt => "dbt",
    }
}

impl TaskKind {
    /// Whether its task only waits for work that runs elsewhere, and so takes none of the places of running tasks.
    #[must_use]
    pub const fn only_waits(self) -> bool {
        matches!(self, Self::RunJob | Self::PipelineRefresh)
    }
}

text_enum! {
    /// When a task runs, by how the tasks of its `after` list ended.
    #[derive(Default)]
    RunIf {
        /// Every one succeeded.
        #[default]
        AllSucceeded => "all_succeeded",
        /// At least one failed.
        AnyFailed => "any_failed",
        /// All ended, however they did.
        AllDone => "all_done",
    }
}

text_enum! {
    /// What a cron fire does while a run of the job is active.
    OverlapPolicy {
        /// Insert the run `skipped` (the default).
        Skip => "skip",
        /// Queue it behind the active run (wait reason `overlap`).
        Queue => "queue",
        /// Cancel the active run, then start.
        Replace => "replace",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_value_round_trips_through_its_text() {
        for s in RunState::ALL {
            assert_eq!(RunState::parse(s.as_str()), Some(*s));
        }
        for s in AttemptState::ALL {
            assert_eq!(AttemptState::parse(s.as_str()), Some(*s));
        }
        for s in WaitReason::ALL {
            assert_eq!(WaitReason::parse(s.as_str()), Some(*s));
        }
        assert_eq!(RunState::parse("paused_by_n_plus_1"), None);
    }

    #[test]
    fn serde_writes_the_stored_text() -> Result<(), serde_json::Error> {
        assert_eq!(serde_json::to_string(&RunState::TimedOut)?, "\"timed_out\"");
        assert_eq!(
            serde_json::to_string(&WaitReason::SmallJobGroupFull)?,
            "\"small_job_group_full\""
        );
        Ok(())
    }

    #[test]
    fn only_a_repair_leaves_a_final_run_and_never_a_skipped_one() {
        for from in RunState::ALL {
            for to in RunState::ALL {
                if from.is_final() && from.can_move_to(*to) {
                    assert_eq!(*to, RunState::Queued, "{from:?} -> {to:?}");
                    assert_ne!(*from, RunState::Skipped);
                }
            }
        }
        assert!(RunState::Failed.can_move_to(RunState::Queued));
        assert!(!RunState::Skipped.can_move_to(RunState::Queued));
    }

    #[test]
    fn a_final_attempt_never_moves() {
        for from in AttemptState::ALL.iter().filter(|s| s.is_final()) {
            for to in AttemptState::ALL {
                assert!(!from.can_move_to(*to), "{from:?} -> {to:?}");
            }
        }
        assert!(AttemptState::Running.can_move_to(AttemptState::Lost));
        assert!(!AttemptState::Pending.can_move_to(AttemptState::Lost));
    }
}
