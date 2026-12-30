// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The order in which the apply loop takes a deployment's resources, and what it does next. Pure: the loop reads the
//! rows, asks [`next`], and writes what it answers, each resource in its own transaction.
//!
//! Creates and updates go in the order secret, schema, table, compute, job; deletes last and in reverse. If any create
//! or update failed, no delete runs: a renamed job whose create failed would otherwise be gone, and the next deploy
//! plans the delete again because the object is still managed.

use crate::compare::Action;

/// The kinds in the order their creates and updates run.
pub const KINDS: [&str; 5] = ["secret", "schema", "table", "compute", "job"];

/// How often the loop starts one resource before it gives up on it: the attempt is counted before each try, so a
/// crash counts too.
pub const MAX_ATTEMPTS: u16 = 3;

/// The words of a resource the loop gave up on. They do not blame it: the cause may be three restarts.
pub const GAVE_UP: &str = "the loop stopped 3 times during this resource";

/// The turn of a change of `kind`: creates and updates by [`KINDS`], then deletes in reverse. `None` for a kind that
/// is not in [`KINDS`].
#[must_use]
pub fn turn(kind: &str, action: Action) -> Option<u32> {
    let rank = u32::try_from(KINDS.iter().position(|k| *k == kind)?).ok()?;
    let count = u32::try_from(KINDS.len()).ok()?;
    Some(match action {
        Action::Create | Action::Update => rank,
        Action::Delete => 2 * count - 1 - rank,
    })
}

/// The state of a resource of a deployment, as `project_deployment_resources.state` holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Not applied yet.
    Pending,
    /// Applied.
    Done,
    /// Tried and failed.
    Failed,
    /// Not tried, and it will not be.
    NotRun,
}

impl State {
    /// The column's value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::NotRun => "not_run",
        }
    }
}

/// One resource of a deployment, as the loop needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    /// Its turn, unique in the deployment.
    pub turn: u32,
    /// What it does.
    pub action: Action,
    /// How far it is.
    pub state: State,
    /// How often the loop started it.
    pub attempts: u16,
}

/// How a deployment ended, as `project_deployments.outcome` holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Every resource was applied.
    Done,
    /// Some were not.
    Partial,
    /// Someone cancelled it; what was applied stays.
    Cancelled,
}

impl Ended {
    /// The column's value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Partial => "partial",
            Self::Cancelled => "cancelled",
        }
    }
}

/// What the loop does next with a deployment. Indexes are into the rows given to [`next`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Count an attempt of this resource, then try it.
    Try(usize),
    /// Mark this resource failed with [`GAVE_UP`].
    GiveUp(usize),
    /// Mark these resources not run.
    NotRun(Vec<usize>),
    /// Every resource is settled: end the deployment so.
    End(Ended),
}

/// The next step for a deployment with `rows`. `cancel_asked`: someone asked to cancel it; the resource in progress
/// has finished, because the loop asks between resources.
#[must_use]
pub fn next(rows: &[Row], cancel_asked: bool) -> Step {
    let pending: Vec<usize> = (0..rows.len())
        .filter(|&i| rows[i].state == State::Pending)
        .collect();
    if cancel_asked {
        return if pending.is_empty() {
            Step::End(Ended::Cancelled)
        } else {
            Step::NotRun(pending)
        };
    }
    let Some(&first) = pending.iter().min_by_key(|&&i| rows[i].turn) else {
        let short = rows.iter().any(|r| r.state != State::Done);
        return Step::End(if short { Ended::Partial } else { Ended::Done });
    };
    if rows[first].action == Action::Delete {
        let failed = rows
            .iter()
            .any(|r| r.action != Action::Delete && r.state == State::Failed);
        if failed {
            let deletes = pending
                .into_iter()
                .filter(|&i| rows[i].action == Action::Delete)
                .collect();
            return Step::NotRun(deletes);
        }
    }
    if rows[first].attempts >= MAX_ATTEMPTS {
        Step::GiveUp(first)
    } else {
        Step::Try(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(turn: u32, action: Action, state: State) -> Row {
        Row {
            turn,
            action,
            state,
            attempts: 0,
        }
    }

    #[test]
    fn creates_go_by_kind_and_deletes_last_in_reverse() {
        let mut turns: Vec<(u32, &str, Action)> = Vec::new();
        for kind in KINDS {
            for action in [Action::Create, Action::Delete] {
                turns.push((turn(kind, action).unwrap_or(u32::MAX), kind, action));
            }
        }
        turns.sort_unstable_by_key(|t| t.0);
        let order: Vec<(&str, Action)> = turns.iter().map(|t| (t.1, t.2)).collect();
        assert_eq!(
            order,
            vec![
                ("secret", Action::Create),
                ("schema", Action::Create),
                ("table", Action::Create),
                ("compute", Action::Create),
                ("job", Action::Create),
                ("job", Action::Delete),
                ("compute", Action::Delete),
                ("table", Action::Delete),
                ("schema", Action::Delete),
                ("secret", Action::Delete),
            ]
        );
        assert_eq!(turn("job", Action::Update), turn("job", Action::Create));
        assert_eq!(turn("volume", Action::Create), None);
    }

    #[test]
    fn takes_the_lowest_pending_turn() {
        let rows = [
            row(4, Action::Create, State::Pending),
            row(1, Action::Create, State::Done),
            row(2, Action::Update, State::Pending),
        ];
        assert_eq!(next(&rows, false), Step::Try(2));
    }

    #[test]
    fn no_rows_is_done() {
        assert_eq!(next(&[], false), Step::End(Ended::Done));
    }

    #[test]
    fn ends_done_only_when_all_are_done() {
        let done = [
            row(0, Action::Create, State::Done),
            row(9, Action::Delete, State::Done),
        ];
        assert_eq!(next(&done, false), Step::End(Ended::Done));
        let short = [
            row(0, Action::Create, State::Failed),
            row(4, Action::Create, State::Done),
            row(9, Action::Delete, State::NotRun),
        ];
        assert_eq!(next(&short, false), Step::End(Ended::Partial));
    }

    #[test]
    fn a_failed_create_goes_on_with_other_creates() {
        let rows = [
            row(2, Action::Create, State::Failed),
            row(4, Action::Update, State::Pending),
        ];
        assert_eq!(next(&rows, false), Step::Try(1));
    }

    #[test]
    fn a_failed_create_or_update_stops_every_delete() {
        for failed in [Action::Create, Action::Update] {
            let rows = [
                row(4, failed, State::Failed),
                row(5, Action::Delete, State::Pending),
                row(9, Action::Delete, State::Pending),
            ];
            assert_eq!(next(&rows, false), Step::NotRun(vec![1, 2]));
        }
    }

    #[test]
    fn a_failed_delete_does_not_stop_the_other_deletes() {
        let rows = [
            row(4, Action::Create, State::Done),
            row(5, Action::Delete, State::Failed),
            row(9, Action::Delete, State::Pending),
        ];
        assert_eq!(next(&rows, false), Step::Try(2));
    }

    #[test]
    fn gives_up_after_three_attempts() {
        let mut rows = [row(0, Action::Create, State::Pending)];
        rows[0].attempts = MAX_ATTEMPTS - 1;
        assert_eq!(next(&rows, false), Step::Try(0));
        rows[0].attempts = MAX_ATTEMPTS;
        assert_eq!(next(&rows, false), Step::GiveUp(0));
    }

    #[test]
    fn cancel_marks_the_rest_not_run_then_ends_cancelled() {
        let rows = [
            row(0, Action::Create, State::Done),
            row(4, Action::Create, State::Pending),
            row(9, Action::Delete, State::Pending),
        ];
        assert_eq!(next(&rows, true), Step::NotRun(vec![1, 2]));
        let settled = [
            row(0, Action::Create, State::Done),
            row(4, Action::Create, State::NotRun),
        ];
        assert_eq!(next(&settled, true), Step::End(Ended::Cancelled));
    }

    #[test]
    fn column_values() {
        let states = [State::Pending, State::Done, State::Failed, State::NotRun];
        assert_eq!(
            states.map(State::as_str),
            ["pending", "done", "failed", "not_run"]
        );
        let ends = [Ended::Done, Ended::Partial, Ended::Cancelled];
        assert_eq!(ends.map(Ended::as_str), ["done", "partial", "cancelled"]);
    }
}
