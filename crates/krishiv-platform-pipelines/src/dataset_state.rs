// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The one word that says how a dataset stands, worked out from what Postgres holds. It never asks an engine, so
//! opening a page wakes no compute.
//!
//! A source is newer than the dataset when it was committed to after the last good refresh **started**: a commit made
//! while the refresh ran may have been missed by it, and showing the dataset as fresh would be wrong.

/// What is known about one source of a dataset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceSeen {
    /// The source is outside the catalog, so nothing here can say when it changed.
    Outside,
    /// The time of the newest commit, in microseconds; absent when no commit of the table is recorded.
    Commit(Option<i64>),
}

/// What Postgres holds about a dataset.
#[derive(Debug, Clone, Default)]
pub(crate) struct Facts<'a> {
    /// A policy keeps the dataset from refreshing.
    pub(crate) blocked: bool,
    /// The state the engine gave to the newest refresh that ended.
    pub(crate) last: Option<&'a str>,
    /// A refresh of the dataset is open.
    pub(crate) running: bool,
    /// Its pipeline is paused.
    pub(crate) paused: bool,
    /// When the last good refresh was committed.
    pub(crate) last_good_us: Option<i64>,
    /// When the last good refresh started to read.
    pub(crate) read_from_us: Option<i64>,
    /// The tables and topics it reads.
    pub(crate) sources: Vec<SourceSeen>,
    /// How far behind its sources the dataset may be.
    pub(crate) lag_us: Option<i64>,
    /// The present time.
    pub(crate) now_us: i64,
}

/// How a dataset stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Standing {
    /// The word for it.
    pub(crate) state: &'static str,
    /// A refresh is open, whatever the word is: a dataset can be `failed` and refreshing again.
    pub(crate) refreshing: bool,
    /// It holds the rows of a good refresh.
    pub(crate) filled: bool,
}

/// How the dataset stands. The first rule that holds gives the word.
pub(crate) fn standing(facts: &Facts<'_>) -> Standing {
    let filled = facts.last_good_us.is_some();
    let state = if facts.blocked {
        "blocked_by_policy"
    } else if facts.last == Some("failed") {
        "failed"
    } else if facts.running {
        "refreshing"
    } else if facts.paused {
        "paused"
    } else if filled {
        age(facts)
    } else {
        "not_filled"
    };
    Standing {
        state,
        refreshing: facts.running,
        filled,
    }
}

/// The word for a dataset that holds rows and that nothing else is the matter with.
fn age(facts: &Facts<'_>) -> &'static str {
    let Some(read_from) = facts.read_from_us.or(facts.last_good_us) else {
        return "unknown";
    };
    let newer = facts.sources.iter().filter_map(|source| match source {
        SourceSeen::Commit(at) => *at,
        SourceSeen::Outside => None,
    });
    // The newest commit that the last refresh may have missed. Without a target, any such commit makes it stale; with
    // one, the dataset is stale once it has been behind for longer than the target.
    let missed = newer.filter(|at| *at >= read_from).max();
    let hidden = facts.sources.is_empty()
        || facts
            .sources
            .iter()
            .any(|s| *s != SourceSeen::Outside && commit(*s).is_none());
    let outside = facts.sources.contains(&SourceSeen::Outside);
    match (missed, facts.lag_us) {
        (Some(_), None) => "stale",
        (Some(_), Some(lag)) if facts.now_us.saturating_sub(read_from) > lag => "stale",
        _ if hidden => "unknown",
        // Its sources cannot be looked at, so all that can be said is that it was loaded.
        _ if outside => "loaded",
        _ => "fresh",
    }
}

const fn commit(source: SourceSeen) -> Option<i64> {
    match source {
        SourceSeen::Commit(at) => at,
        SourceSeen::Outside => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Facts, SourceSeen, standing};

    fn good() -> Facts<'static> {
        Facts {
            last: Some("completed"),
            last_good_us: Some(200),
            read_from_us: Some(100),
            sources: vec![SourceSeen::Commit(Some(50))],
            now_us: 1_000,
            ..Facts::default()
        }
    }

    #[test]
    fn the_first_rule_that_holds_gives_the_word() {
        let mut facts = Facts {
            blocked: true,
            last: Some("failed"),
            running: true,
            paused: true,
            sources: vec![SourceSeen::Commit(Some(150))],
            ..good()
        };
        assert_eq!(standing(&facts).state, "blocked_by_policy");
        facts.blocked = false;
        assert_eq!(standing(&facts).state, "failed");
        assert!(
            standing(&facts).refreshing,
            "a failed dataset can be refreshing again"
        );
        facts.last = Some("completed");
        assert_eq!(standing(&facts).state, "refreshing");
        facts.running = false;
        assert_eq!(standing(&facts).state, "paused");
        facts.paused = false;
        assert_eq!(standing(&facts).state, "stale");
        facts.sources = vec![SourceSeen::Commit(Some(50))];
        assert_eq!(standing(&facts).state, "fresh");
    }

    #[test]
    fn a_dataset_that_was_never_filled_is_not_fresh() {
        let never = Facts {
            last: None,
            last_good_us: None,
            read_from_us: None,
            ..good()
        };
        assert_eq!(standing(&never).state, "not_filled");
        assert!(!standing(&never).filled);
        let failed = Facts {
            last: Some("failed"),
            ..never
        };
        assert_eq!(standing(&failed).state, "failed");
        assert!(!standing(&failed).filled);
    }

    #[test]
    fn a_commit_made_while_the_refresh_ran_makes_it_stale() {
        let during = Facts {
            sources: vec![SourceSeen::Commit(Some(150))],
            ..good()
        };
        assert_eq!(standing(&during).state, "stale");
        let without_start = Facts {
            read_from_us: None,
            ..during
        };
        assert_eq!(
            standing(&without_start).state,
            "fresh",
            "only the commit time is known"
        );
    }

    #[test]
    fn a_target_allows_the_dataset_to_be_behind_for_that_long() {
        let behind = Facts {
            sources: vec![SourceSeen::Commit(Some(150))],
            lag_us: Some(2_000),
            ..good()
        };
        assert_eq!(standing(&behind).state, "fresh");
        assert_eq!(
            standing(&Facts {
                lag_us: Some(500),
                ..behind
            })
            .state,
            "stale"
        );
    }

    #[test]
    fn a_source_that_cannot_be_seen_is_never_called_fresh() {
        let hidden = Facts {
            sources: vec![SourceSeen::Commit(Some(50)), SourceSeen::Commit(None)],
            ..good()
        };
        assert_eq!(standing(&hidden).state, "unknown");
        assert_eq!(
            standing(&Facts {
                sources: vec![],
                ..good()
            })
            .state,
            "unknown"
        );
        let outside = Facts {
            sources: vec![SourceSeen::Commit(Some(50)), SourceSeen::Outside],
            ..good()
        };
        assert_eq!(standing(&outside).state, "loaded");
        let newer = Facts {
            sources: vec![SourceSeen::Outside, SourceSeen::Commit(Some(150))],
            ..good()
        };
        assert_eq!(
            standing(&newer).state,
            "stale",
            "one newer source is enough"
        );
    }

    #[test]
    fn a_word_that_is_not_known_here_is_not_read_as_a_failure() {
        assert_eq!(
            standing(&Facts {
                last: Some("superseded_v9"),
                ..good()
            })
            .state,
            "fresh"
        );
    }
}
