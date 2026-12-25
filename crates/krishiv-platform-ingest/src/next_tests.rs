// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The cases of a stream's loads, played on a small table: `World::commit` does what the engine does with a write key.

use super::*;
use Position::{Number, Time};

fn source() -> SourceKey {
    SourceKey {
        connection: Uuid::from_u128(1),
        remote: "public.orders".to_owned(),
    }
}

fn append(cursor: &str) -> Settings {
    Settings {
        mode: Mode::Append,
        cursor: Some(cursor.to_owned()),
    }
}

fn full() -> Settings {
    Settings {
        mode: Mode::Full,
        cursor: None,
    }
}

/// A table, the platform's rows, and the definition in force.
struct World {
    table: Table,
    issued: Vec<Load>,
    settings: Settings,
    highest: Option<Position>,
    answer: Option<Answer>,
    ids: i64,
}

impl World {
    fn new(settings: Settings, highest: i128) -> Self {
        Self {
            table: Table::default(),
            issued: Vec::new(),
            settings,
            highest: Some(Number(highest)),
            answer: None,
            ids: 0,
        }
    }

    fn next(&self, run: u128) -> Step {
        next(
            &self.table,
            &Stream {
                source: &source(),
                settings: &self.settings,
                run: Uuid::from_u128(run),
                issued: &self.issued,
                highest: self.highest,
                answer: self.answer.as_ref(),
            },
        )
    }

    /// Why the stream has to ask, if it does.
    fn why(&self, run: u128) -> Option<Why> {
        match self.next(run) {
            Step::Ask(question) => Some(question.why),
            _ => None,
        }
    }

    /// The user answers the question that the stream asks now.
    fn answer(&mut self, choice: Choice) {
        let step = self.next(u128::MAX);
        assert!(matches!(step, Step::Ask(_)), "asks nothing: {step:?}");
        if let Step::Ask(question) = step {
            self.answer = Some(Answer { question, choice });
        }
    }

    /// Asks, and writes the row of an issued load. Gives the number of the load to run.
    fn start(&mut self, run: u128) -> Option<u64> {
        match self.next(run) {
            Step::Resume(load) => Some(load.number),
            Step::Issue {
                number,
                range,
                answered,
            } => {
                if answered {
                    self.answer = None;
                }
                self.issued.push(Load {
                    number,
                    settings: self.settings.clone(),
                    range,
                    run: Uuid::from_u128(run),
                    base: self.table.current,
                });
                Some(number)
            }
            _ => None,
        }
    }

    /// Commits under a write key as the engine does. Gives whether anything was written.
    fn commit_key(&mut self, write_key: Option<String>) -> bool {
        if write_key.is_some()
            && self
                .table
                .snapshots
                .iter()
                .any(|s| s.write_key == write_key)
        {
            return false;
        }
        self.ids += 1;
        self.table.snapshots.push(Snapshot {
            id: self.ids,
            parent: self.table.current,
            write_key,
        });
        self.table.current = Some(self.ids);
        true
    }

    fn commit(&mut self, number: u64) -> bool {
        self.commit_key(Some(source().write_key(number)))
    }

    /// A commit by someone else, such as compaction.
    fn other(&mut self) {
        self.commit_key(None);
    }

    /// One load from start to commit; gives its number.
    fn load(&mut self, run: u128) -> Option<u64> {
        let number = self.start(run)?;
        assert!(self.commit(number), "load {number} wrote nothing");
        Some(number)
    }

    fn range(&self, number: u64) -> Option<(Option<Position>, Option<Position>, bool)> {
        let load = self.issued.iter().find(|load| load.number == number)?;
        Some((load.range.from, load.range.to, load.range.replace))
    }

    fn expire(&mut self, ids: &[i64]) {
        self.table.snapshots.retain(|s| !ids.contains(&s.id));
    }
}

#[test]
fn loads_follow_each_other_without_a_gap() {
    let mut w = World::new(append("id"), 100);
    assert_eq!(w.load(1), Some(1));
    assert_eq!(w.range(1), Some((None, Some(Number(100)), false)));
    assert_eq!(w.next(2), Step::Nothing);
    w.highest = Some(Number(150));
    w.other();
    assert_eq!(w.load(2), Some(2));
    assert_eq!(
        w.range(2),
        Some((Some(Number(100)), Some(Number(150)), false))
    );
}

#[test]
fn an_empty_source_or_a_lower_highest_value_loads_nothing() {
    let mut w = World::new(append("id"), 100);
    w.highest = None;
    assert_eq!(w.next(1), Step::Nothing);
    w.highest = Some(Number(100));
    w.load(1);
    w.highest = Some(Number(90));
    assert_eq!(w.next(2), Step::Nothing);
}

#[test]
fn a_worker_that_dies_before_the_commit_leaves_the_load_to_the_retry() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.highest = Some(Number(150));
    assert_eq!(w.start(2), Some(2));
    // The source and the table move on before the retry, which still has the old end.
    w.highest = Some(Number(180));
    w.other();
    assert_eq!(w.start(2), Some(2));
    assert_eq!(
        w.range(2),
        Some((Some(Number(100)), Some(Number(150)), false))
    );
    // Also for a new run, which then goes on to the rest.
    assert_eq!(w.load(3), Some(2));
    assert_eq!(w.load(3), Some(3));
    assert_eq!(
        w.range(3),
        Some((Some(Number(150)), Some(Number(180)), false))
    );
}

#[test]
fn a_first_load_that_was_not_committed_is_repeated() {
    for table_has_commits in [false, true] {
        let mut w = World::new(append("id"), 100);
        if table_has_commits {
            w.other();
        }
        assert_eq!(w.start(1), Some(1));
        w.other();
        w.highest = Some(Number(150));
        assert_eq!(w.start(2), Some(1));
    }
}

#[test]
fn a_worker_that_dies_after_the_commit_does_not_load_again() {
    for settings in [append("id"), full()] {
        let mut w = World::new(settings, 100);
        w.load(1);
        w.highest = Some(Number(150));
        assert_eq!(w.next(1), Step::Nothing);
    }
}

#[test]
fn two_attempts_at_once_commit_one_load() {
    let mut w = World::new(append("id"), 100);
    let (a, b) = (w.start(1), w.start(1));
    assert_eq!(a, b);
    assert!(w.commit(1));
    assert!(!w.commit(1));
}

#[test]
fn a_full_load_is_new_for_each_run_and_a_delayed_one_cannot_replace_a_newer() {
    let mut w = World::new(full(), 0);
    w.highest = None;
    assert_eq!(w.load(1), Some(1));
    assert_eq!(w.load(2), Some(2));
    assert_eq!(w.range(2), Some((None, None, true)));
    assert!(!w.commit(1));
}

#[test]
fn a_full_load_that_was_not_committed_is_finished_first() {
    let mut w = World::new(full(), 0);
    w.load(1);
    assert_eq!(w.start(2), Some(2));
    assert_eq!(w.load(3), Some(2));
    assert_eq!(w.load(3), Some(3));
    assert_eq!(w.next(3), Step::Nothing);
}

#[test]
fn a_rollback_loads_the_range_again_under_a_new_number() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.highest = Some(Number(150));
    w.load(2);
    w.table.current = Some(1);
    assert_eq!(w.load(3), Some(3));
    assert_eq!(
        w.range(3),
        Some((Some(Number(100)), Some(Number(150)), false))
    );
}

#[test]
fn a_rollback_to_before_the_first_load_starts_again_while_the_whole_history_is_there() {
    let mut w = World::new(append("id"), 100);
    w.other();
    w.load(1);
    w.highest = Some(Number(150));
    w.load(2);
    w.table.current = Some(1);
    assert_eq!(w.load(3), Some(3));
    assert_eq!(w.range(3), Some((None, Some(Number(150)), false)));
}

#[test]
fn a_rollback_under_an_uncommitted_load_starts_from_the_older_position() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.highest = Some(Number(150));
    w.load(2);
    w.highest = Some(Number(180));
    assert_eq!(w.start(3), Some(3));
    w.table.current = Some(1);
    assert_eq!(w.load(4), Some(4));
    assert_eq!(
        w.range(4),
        Some((Some(Number(100)), Some(Number(180)), false))
    );
}

#[test]
fn a_rollback_of_other_commits_only_keeps_the_uncommitted_load() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.other();
    w.highest = Some(Number(150));
    assert_eq!(w.start(2), Some(2));
    w.table.current = Some(1);
    assert_eq!(w.start(3), Some(2));
}

#[test]
fn a_changed_mode_or_cursor_waits_for_the_user() {
    for (before, after) in [
        (full(), append("id")),
        (append("id"), full()),
        (append("id"), append("updated_at")),
    ] {
        let mut w = World::new(before.clone(), 100);
        w.load(1);
        w.settings = after.clone();
        assert_eq!(w.why(2), Some(Why::SettingsChanged { loaded: before }));
        w.answer(Choice::Replace);
        assert_eq!(w.load(2), Some(2));
        let to = (after.mode == Mode::Append).then_some(Number(100));
        assert_eq!(w.range(2), Some((None, to, true)));
        assert_eq!(w.answer, None);
    }
}

#[test]
fn append_full_append_stops_at_the_full_load() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.settings = full();
    w.answer(Choice::Replace);
    w.load(2);
    w.settings = append("id");
    w.highest = Some(Number(200));
    assert_eq!(w.why(3), Some(Why::SettingsChanged { loaded: full() }));
    w.answer(Choice::Replace);
    w.load(3);
    w.highest = Some(Number(250));
    assert_eq!(w.load(4), Some(4));
    assert_eq!(
        w.range(4),
        Some((Some(Number(200)), Some(Number(250)), false))
    );
}

#[test]
fn a_start_value_keeps_the_rows_and_does_not_fit_a_full_load() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.settings = append("at");
    w.highest = Some(Time(900));
    w.answer(Choice::StartAfter(Time(500)));
    assert_eq!(w.load(2), Some(2));
    assert_eq!(w.range(2), Some((Some(Time(500)), Some(Time(900)), false)));

    w.settings = full();
    w.answer(Choice::StartAfter(Time(500)));
    assert_eq!(
        w.why(3),
        Some(Why::SettingsChanged {
            loaded: append("at")
        })
    );
}

#[test]
fn an_answer_is_good_for_the_retries_of_its_load_and_not_after_a_rollback() {
    let mut w = World::new(full(), 100);
    w.load(1);
    w.settings = append("id");
    w.answer(Choice::Replace);
    assert_eq!(w.start(2), Some(2));
    assert_eq!(w.answer, None);
    assert_eq!(w.load(3), Some(2));
    w.table.current = Some(1);
    assert_eq!(w.why(4), Some(Why::SettingsChanged { loaded: full() }));
}

#[test]
fn an_unused_answer_does_not_agree_to_a_later_replacement() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.settings = full();
    w.answer(Choice::Replace);
    // The change is taken back before a run used the answer, and the stream goes on.
    w.settings = append("id");
    w.highest = Some(Number(150));
    assert_eq!(w.load(2), Some(2));
    assert!(w.answer.is_some());
    // The same change again is a new question: the table has more rows now.
    w.settings = full();
    let loaded = append("id");
    assert_eq!(w.why(3), Some(Why::SettingsChanged { loaded }));
    w.answer(Choice::Replace);
    assert_eq!(w.load(3), Some(3));
}

#[test]
fn an_answer_is_only_for_its_settings_and_its_newest_load() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.highest = Some(Number(150));
    w.load(2);
    w.settings = append("nr");
    w.answer(Choice::Replace);
    let loaded = append("id");
    let changed = Some(Why::SettingsChanged { loaded });
    // Another change than the one the user saw.
    w.settings = full();
    assert_eq!(w.why(3), changed);
    // A rollback under the answer.
    w.settings = append("nr");
    w.table.current = Some(1);
    assert_eq!(w.why(3), changed);
    // The state that the user saw.
    w.table.current = Some(2);
    assert_eq!(w.load(3), Some(3));
}

#[test]
fn a_start_value_of_another_type_leaves_the_question() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.settings = append("at");
    w.highest = Some(Time(900));
    w.answer(Choice::StartAfter(Number(100)));
    let loaded = append("id");
    assert_eq!(w.why(2), Some(Why::SettingsChanged { loaded }));
    w.answer(Choice::StartAfter(Time(500)));
    assert_eq!(w.load(2), Some(2));
}

#[test]
fn a_rollback_of_other_commits_only_keeps_the_uncommitted_full_load() {
    let mut w = World::new(full(), 0);
    w.load(1);
    w.other();
    assert_eq!(w.start(2), Some(2));
    w.table.current = Some(1);
    assert_eq!(w.start(3), Some(2));
}

#[test]
fn a_used_highest_number_stops_the_stream() {
    let mut w = World::new(append("id"), 100);
    w.commit(u64::MAX);
    assert_eq!(w.next(1), Step::NoNumberLeft);
}

#[test]
fn an_uncommitted_load_of_other_settings_is_given_up() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.highest = Some(Number(150));
    assert_eq!(w.start(2), Some(2));
    w.settings = append("nr");
    assert_eq!(
        w.why(3),
        Some(Why::SettingsChanged {
            loaded: append("id")
        })
    );
    w.answer(Choice::Replace);
    assert_eq!(w.load(3), Some(3));

    // Nothing was ever committed: there are no rows to ask about.
    let mut w = World::new(append("id"), 100);
    w.start(1);
    w.settings = append("nr");
    assert_eq!(w.load(2), Some(2));
    assert_eq!(w.range(2), Some((None, Some(Number(100)), false)));
}

#[test]
fn expired_history_is_no_position_until_the_user_chooses() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.other();
    w.highest = Some(Number(150));
    w.expire(&[1]);
    assert_eq!(w.why(2), Some(Why::HistoryCut));
    w.answer(Choice::StartAfter(Number(100)));
    assert_eq!(w.start(2), Some(2));
    assert_eq!(w.start(3), Some(2));
    assert!(w.commit(2));
    w.highest = Some(Number(180));
    assert_eq!(w.load(4), Some(3));
}

/// Load 1 is committed and expired; load 2 was issued after it and not committed. Its base is there, and that says
/// nothing about load 1.
#[test]
fn the_base_of_a_later_load_does_not_make_the_stream_new() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.other();
    w.highest = Some(Number(150));
    assert_eq!(w.start(2), Some(2));
    w.expire(&[1]);
    assert_eq!(w.start(3), Some(2));
    w.settings = append("nr");
    assert_eq!(w.why(4), Some(Why::HistoryCut));
}

#[test]
fn a_load_without_a_row_is_no_position_and_its_number_is_not_used_again() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.issued.clear();
    assert_eq!(w.why(2), Some(Why::UnknownLoad(1)));
    w.answer(Choice::Replace);
    assert_eq!(w.start(2), Some(2));
    assert_eq!(w.start(3), Some(2));
    assert!(w.commit(2));
}

#[test]
fn a_cursor_of_another_type_is_no_position() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.highest = Some(Time(900));
    assert_eq!(w.why(2), Some(Why::CursorType));
    w.answer(Choice::Replace);
    assert_eq!(w.load(2), Some(2));
}

#[test]
fn other_streams_and_the_order_of_the_list_do_not_matter() {
    let mut w = World::new(append("id"), 100);
    let other = SourceKey {
        connection: Uuid::from_u128(2),
        remote: "public.orders".to_owned(),
    };
    w.commit_key(Some(other.write_key(9)));
    assert_eq!(w.load(1), Some(1));
    w.commit_key(Some(other.write_key(10)));
    w.table.snapshots.reverse();
    w.highest = Some(Number(150));
    assert_eq!(w.load(2), Some(2));
    w.issued.reverse();
    w.highest = Some(Number(180));
    assert_eq!(w.load(3), Some(3));
}

#[test]
fn damaged_metadata_with_a_circle_ends() {
    let mut w = World::new(append("id"), 100);
    w.load(1);
    w.table.snapshots = vec![
        Snapshot {
            id: 1,
            parent: Some(2),
            write_key: None,
        },
        Snapshot {
            id: 2,
            parent: Some(1),
            write_key: None,
        },
    ];
    assert_eq!(w.why(2), Some(Why::HistoryCut));
}
