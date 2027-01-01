// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a run is asked to compute, and what the engine's words about it mean.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_types::ApiError;

use crate::checks::bad_field;
use crate::seams::{DatasetClass, DatasetKind, DryRun, Member};

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    /// Every dataset it was asked for is up to date.
    Completed,
    /// It failed. Datasets that were committed before stay.
    Failed,
    /// It was stopped. Datasets that were committed before stay.
    Cancelled,
}

impl RunEnd {
    /// The state of the run's row.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// The end that the engine's `status` of a run names, or `None` while it is not over. A word this program does not
    /// know is not an end: only a known one lets the next run start.
    #[must_use]
    pub fn of_engine(status: &str) -> Option<Self> {
        match status.to_ascii_lowercase().as_str() {
            "succeeded" | "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" | "canceled" | "stopped" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// The state of a dataset in a run, from the engine's `status` of its flow. A word this program does not know is kept.
#[must_use]
pub fn dataset_state(status: &str) -> &str {
    match status.to_ascii_uppercase().as_str() {
        "QUEUED" => "queued",
        "STARTING" | "PLANNING" | "RUNNING" => "running",
        "COMPLETED" | "SUCCEEDED" | "IDLE" => "completed",
        "FAILED" => "failed",
        "SKIPPED" => "skipped",
        "STOPPED" | "CANCELLED" | "CANCELED" => "cancelled",
        "EXCLUDED" => "not_selected",
        _ => status,
    }
}

/// Whether a dataset in `state` will not change any more in its run.
#[must_use]
pub fn dataset_is_over(state: &str) -> bool {
    matches!(
        state,
        "completed" | "failed" | "skipped" | "cancelled" | "not_selected"
    )
}

/// The state of a dataset that was in `state` when its run ended as `end`.
#[must_use]
pub fn dataset_at_end(state: &str, end: RunEnd) -> &str {
    if dataset_is_over(state) {
        state
    } else if state == "queued" && end == RunEnd::Failed {
        "skipped"
    } else {
        end.as_str()
    }
}

/// What a caller asks a run to compute.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Asked {
    /// The datasets to bring up to date. Nothing here and in `full_refresh` is every dataset.
    pub datasets: Vec<String>,
    /// Whether what reads them is computed too.
    pub include_downstream: bool,
    /// The datasets to compute from the start.
    pub full_refresh: Vec<String>,
}

impl Asked {
    /// Whether this asks for every dataset.
    pub(crate) fn whole(&self) -> bool {
        self.datasets.is_empty() && self.full_refresh.is_empty()
    }
}

/// The condition that a row of `updates` was asked for every dataset, for the alias `$u`. Rows written before
/// `every_dataset` was there, or by a server that does not know it yet, say it with two empty lists.
macro_rules! asked_whole {
    ($u:literal) => {
        concat!(
            "(",
            $u,
            ".every_dataset OR (",
            $u,
            ".requested_datasets = '{}' AND ",
            $u,
            ".full_refresh = '{}'))"
        )
    };
}
pub(crate) use asked_whole;

/// What the engine is asked to compute: it computes the named datasets and no other.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// The datasets, sorted; empty for every one. It holds those of `full_refresh` too.
    pub datasets: Vec<String>,
    /// The datasets among them to compute from the start, sorted.
    pub full_refresh: Vec<String>,
}

/// Whether a run can compute `member` by itself.
pub(crate) fn runs(member: &Member) -> bool {
    member.class != DatasetClass::Removed && member.kind != DatasetKind::TemporaryView
}

/// The names of all the datasets of `run` that a run computes.
pub(crate) fn every(run: &DryRun) -> Vec<String> {
    run.members
        .iter()
        .filter(|member| runs(member))
        .map(|member| member.name.clone())
        .collect()
}

/// Finds what `asked` means in the deployed graph `run`.
///
/// # Errors
/// A name that is no dataset of the graph, or a temporary view, which has no data to compute; a full refresh of a
/// dataset that has no table.
pub fn select(run: &DryRun, asked: &Asked) -> Result<Selection, ApiError> {
    let known: BTreeMap<&str, &Member> = run
        .members
        .iter()
        .filter(|member| member.class != DatasetClass::Removed)
        .map(|member| (member.name.as_str(), member))
        .collect();
    let check = |field: &str, names: &[String], fits: fn(&Member) -> bool, problem: &str| {
        for name in names {
            let member = known.get(name.as_str()).ok_or_else(|| {
                bad_field(field, "names a dataset that is not in the live version")
            })?;
            if !fits(member) {
                return Err(bad_field(field, problem));
            }
        }
        Ok(())
    };
    check(
        "datasets",
        &asked.datasets,
        runs,
        "names a temporary view, which keeps no data",
    )?;
    check(
        "full_refresh",
        &asked.full_refresh,
        Member::has_table,
        "names a dataset that has no table",
    )?;

    let full: BTreeSet<&str> = asked.full_refresh.iter().map(String::as_str).collect();
    let mut chosen: BTreeSet<&str> = asked.datasets.iter().map(String::as_str).collect();
    chosen.extend(&full);
    if asked.include_downstream {
        add_readers(&known, &mut chosen);
    }
    let owned = |names: BTreeSet<&str>| names.into_iter().map(str::to_owned).collect();
    Ok(Selection {
        datasets: owned(chosen),
        full_refresh: owned(full),
    })
}

/// The datasets of `full_refresh` that can lose rows by it and are not in `confirmed`, each once.
///
/// A streaming table reads its sources from their start, and a source may no longer have what the table holds. Nothing
/// here knows whether it does, so every streaming table counts. A materialized view is computed from tables.
pub(crate) fn unconfirmed<'a>(
    run: &'a DryRun,
    full_refresh: &[String],
    confirmed: &[String],
) -> BTreeSet<&'a str> {
    run.members
        .iter()
        .filter(|m| m.kind == DatasetKind::StreamingTable && m.class != DatasetClass::Removed)
        .filter(|m| full_refresh.contains(&m.name) && !confirmed.contains(&m.name))
        .map(|m| m.name.as_str())
        .collect()
}

/// Adds to `chosen` everything that reads it, also through temporary views.
fn add_readers<'a>(known: &BTreeMap<&'a str, &'a Member>, chosen: &mut BTreeSet<&'a str>) {
    let mut readers: BTreeMap<&str, Vec<&'a Member>> = BTreeMap::new();
    for member in known.values() {
        for read in &member.reads {
            readers.entry(read.as_str()).or_default().push(member);
        }
    }
    let mut open: Vec<&str> = chosen.iter().copied().collect();
    let mut seen: BTreeSet<&str> = chosen.clone();
    while let Some(name) = open.pop() {
        for reader in readers.get(name).into_iter().flatten() {
            if seen.insert(&reader.name) {
                open.push(&reader.name);
                if runs(reader) {
                    chosen.insert(&reader.name);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test fails by panicking, and the message says where"
    )]

    use super::*;

    fn member(name: &str, kind: DatasetKind, reads: &[&str]) -> Member {
        Member {
            name: name.to_owned(),
            kind,
            class: DatasetClass::Unchanged,
            operators_match: true,
            reasons: Vec::new(),
            lints: Vec::new(),
            columns: Vec::new(),
            reads: reads.iter().map(|read| (*read).to_owned()).collect(),
            user_code: false,
            check_actions: Vec::new(),
            checks: Vec::new(),
            auto_cdc: false,
            connections: Vec::new(),
            changes: Vec::new(),
        }
    }

    /// raw → (view) clean → daily → out; raw → audit; gone was removed and read raw.
    fn graph() -> DryRun {
        let mut gone = member("gone", DatasetKind::MaterializedView, &["raw"]);
        gone.class = DatasetClass::Removed;
        DryRun {
            graph: "g".to_owned(),
            fingerprint: "f".to_owned(),
            compared_with: None,
            members: vec![
                member("raw", DatasetKind::StreamingTable, &["main.src.orders"]),
                member("clean", DatasetKind::TemporaryView, &["raw"]),
                member("daily", DatasetKind::MaterializedView, &["clean"]),
                member("out", DatasetKind::Sink, &["daily"]),
                member("audit", DatasetKind::MaterializedView, &["raw"]),
                gone,
            ],
        }
    }

    fn asked(datasets: &[&str], include_downstream: bool, full_refresh: &[&str]) -> Asked {
        let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        Asked {
            datasets: owned(datasets),
            include_downstream,
            full_refresh: owned(full_refresh),
        }
    }

    #[test]
    fn nothing_named_is_everything() {
        let all = select(&graph(), &asked(&[], true, &[])).unwrap();
        assert_eq!(all, Selection::default());
    }

    #[test]
    fn only_the_named_datasets_run_without_their_readers() {
        let one = select(&graph(), &asked(&["raw", "raw"], false, &[])).unwrap();
        assert_eq!(one.datasets, ["raw"]);
        assert!(one.full_refresh.is_empty());
    }

    #[test]
    fn readers_are_found_through_a_view_which_is_not_named_itself() {
        let down = select(&graph(), &asked(&["raw"], true, &[])).unwrap();
        assert_eq!(down.datasets, ["audit", "daily", "out", "raw"]);
        let down = select(&graph(), &asked(&["daily"], true, &[])).unwrap();
        assert_eq!(down.datasets, ["daily", "out"]);
    }

    #[test]
    fn a_full_refresh_is_selected_and_its_readers_are_only_updated() {
        let full = select(&graph(), &asked(&[], true, &["daily"])).unwrap();
        assert_eq!(full.datasets, ["daily", "out"]);
        assert_eq!(full.full_refresh, ["daily"]);
    }

    #[test]
    fn a_circle_of_reads_ends() {
        let mut run = graph();
        run.members[0].reads.push("daily".to_owned());
        let down = select(&run, &asked(&["daily"], true, &[])).unwrap();
        assert_eq!(down.datasets, ["audit", "daily", "out", "raw"]);
    }

    #[test]
    fn names_that_cannot_run_are_refused() {
        for ask in [
            asked(&["nothing"], false, &[]),
            asked(&["gone"], false, &[]),
            asked(&["clean"], false, &[]),
            asked(&[], false, &["out"]),
            asked(&[], false, &["clean"]),
        ] {
            assert!(select(&graph(), &ask).is_err(), "{ask:?}");
        }
    }

    #[test]
    fn an_unknown_word_of_the_engine_is_shown_and_ends_nothing() {
        assert_eq!(RunEnd::of_engine("paused_by_moon"), None);
        assert_eq!(RunEnd::of_engine("queued"), None);
        assert_eq!(RunEnd::of_engine("running"), None);
        assert_eq!(dataset_state("Rewinding"), "Rewinding");
        assert!(!dataset_is_over("Rewinding"));
        assert_eq!(dataset_at_end("Rewinding", RunEnd::Completed), "completed");
    }

    #[test]
    fn the_words_of_the_engine_have_one_meaning() {
        assert_eq!(RunEnd::of_engine("succeeded"), Some(RunEnd::Completed));
        assert_eq!(RunEnd::of_engine("FAILED"), Some(RunEnd::Failed));
        assert_eq!(RunEnd::of_engine("cancelled"), Some(RunEnd::Cancelled));
        for (word, state) in [
            ("QUEUED", "queued"),
            ("STARTING", "running"),
            ("PLANNING", "running"),
            ("RUNNING", "running"),
            ("COMPLETED", "completed"),
            ("IDLE", "completed"),
            ("FAILED", "failed"),
            ("SKIPPED", "skipped"),
            ("STOPPED", "cancelled"),
            ("EXCLUDED", "not_selected"),
        ] {
            assert_eq!(dataset_state(word), state);
        }
    }

    #[test]
    fn the_end_of_a_run_decides_what_was_not_over() {
        assert_eq!(dataset_at_end("completed", RunEnd::Failed), "completed");
        assert_eq!(dataset_at_end("queued", RunEnd::Failed), "skipped");
        assert_eq!(dataset_at_end("running", RunEnd::Failed), "failed");
        assert_eq!(dataset_at_end("queued", RunEnd::Cancelled), "cancelled");
    }
}
