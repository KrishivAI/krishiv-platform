// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Records ingest before the database: position, member, unread lines and the window.

use jiff::civil::{Date, date};
use krishiv_platform_api::RouteTable;
use krishiv_platform_api::internal::CallerKind;
use krishiv_platform_collector::reader::{Line, Position};
use krishiv_platform_collector::run::IngestBatch;
use krishiv_platform_records::ingest::{
    INGEST, IngestCounts, Refusal, Window, ingest_entries, prepare,
};

/// 2025-12-03 22:13:20 UTC.
const MS: i64 = 1_764_800_000_000;
const DAY_MS: i64 = 86_400_000;

fn today() -> Date {
    date(2025, 12, 3)
}

fn window() -> Window {
    Window {
        today: today(),
        oldest_kept: None,
    }
}

fn query(compute: &str) -> String {
    format!(
        r#""query":{{"query_id":"q1","session_id":"s1","principal":"p@x","delegated_by":null,"compute_id":"{compute}","trace_id":null,"tags":{{}},"stage_id":null,"task_id":null,"attempt":null,"worker_id":null}}"#
    )
}

fn submitted(compute: &str, ms: i64) -> String {
    format!(
        r#"{{"schema":"krishiv.event.v1","minor":1,"seq":0,"emitted_at_ms":{ms},"kind":"submitted",{},"statement_class":"query","text":"SELECT 1"}}"#,
        query(compute)
    )
}

fn progress(compute: &str, usage_compute: &str) -> String {
    format!(
        r#"{{"schema":"krishiv.event.v1","minor":1,"seq":3,"emitted_at_ms":{MS},"kind":"progress",{},"usage":{{"record_id":{{"session_id":"s1","query_id":"q1","worker_id":null,"seq":3}},"kind":"progress","principal":"p@x","delegated_by":null,"session_id":"s1","compute_id":"{usage_compute}","workload_class":null,"resource_group":null,"statement_class":null,"window_start_ms":{MS},"window_end_ms":{MS},"wall_ns":null,"queued_ns":null,"cpu_ns":null,"bytes_scanned":null,"rows_read":null,"files_read":null,"bytes_written":null,"rows_written":null,"files_written":null,"spill_bytes":null,"spill_files":null,"peak_memory_bytes":null,"result_cache_hit":false}}}}"#,
        query(compute)
    )
}

fn pos(generation: u64, line: u64) -> Position {
    Position { generation, line }
}

fn batch(lines: &[(u64, u64, String)], through: Position, final_batch: bool) -> IngestBatch {
    IngestBatch {
        records: lines
            .iter()
            .map(|(generation, line, text)| Line {
                generation: *generation,
                line: *line,
                text: text.clone(),
                lost_before: 0,
            })
            .collect(),
        through,
        final_batch,
        read_through: None,
        lost: None,
        buffer_full: false,
    }
}

#[test]
fn a_first_batch_is_taken_whole_and_moves_the_position() -> Result<(), Refusal> {
    let b = batch(
        &[(1, 1, submitted("c1", MS)), (1, 2, progress("c1", "c1"))],
        pos(1, 3),
        true,
    );
    let p = prepare(b, None, &["c1"], window())?;
    assert_eq!(
        p.records.iter().map(|r| r.at).collect::<Vec<_>>(),
        [pos(1, 1), pos(1, 2)]
    );
    assert_eq!(p.records[1].event.seq, 3);
    assert_eq!(p.position, pos(1, 3));
    assert!(p.final_batch);
    assert_eq!(p.counts, IngestCounts::default());
    Ok(())
}

#[test]
fn records_at_or_below_the_stored_position_are_dropped_and_counted() -> Result<(), Refusal> {
    let b = batch(
        &[
            (1, 4, submitted("c1", MS)),
            (1, 5, "not json".to_owned()),
            (2, 1, submitted("c1", MS)),
        ],
        pos(2, 1),
        false,
    );
    let p = prepare(b, Some(pos(1, 5)), &["c1"], window())?;
    assert_eq!(
        p.records.iter().map(|r| r.at).collect::<Vec<_>>(),
        [pos(2, 1)]
    );
    assert_eq!(p.counts.duplicates, 2);
    assert_eq!(p.counts.invalid, 0);
    assert_eq!(p.position, pos(2, 1));
    Ok(())
}

#[test]
fn a_replayed_batch_moves_the_position_nowhere() -> Result<(), Refusal> {
    let b = batch(&[(1, 1, submitted("c1", MS))], pos(1, 1), false);
    let p = prepare(b, Some(pos(3, 7)), &["c1"], window())?;
    assert!(p.records.is_empty());
    assert_eq!(p.counts.duplicates, 1);
    assert_eq!(p.position, pos(3, 7));
    Ok(())
}

#[test]
fn a_record_after_a_gap_is_taken() -> Result<(), Refusal> {
    let b = batch(&[(5, 9, submitted("c1", MS))], pos(5, 9), false);
    let p = prepare(b, Some(pos(2, 3)), &["c1"], window())?;
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.position, pos(5, 9));
    Ok(())
}

#[test]
fn another_compute_refuses_the_batch_whole() {
    let b = batch(
        &[(1, 1, submitted("c1", MS)), (1, 2, submitted("c2", MS))],
        pos(1, 2),
        false,
    );
    assert_eq!(
        prepare(b, None, &["c1"], window()),
        Err(Refusal::OtherMember {
            at: pos(1, 2),
            named: "c2".to_owned()
        })
    );
}

#[test]
fn each_of_the_computes_names_is_its_own() -> Result<(), Refusal> {
    let b = batch(
        &[
            (1, 1, submitted("ws/c1", MS)),
            (1, 2, progress("ws/c1", "ws/c1")),
            (1, 3, submitted("c1", MS)),
        ],
        pos(1, 3),
        false,
    );
    let p = prepare(b, None, &["c1", "ws/c1"], window())?;
    assert_eq!(p.records.len(), 3);
    // The query's name is the caller's, its usage record's is not.
    let b = batch(&[(1, 1, progress("ws/c1", "other/c1"))], pos(1, 1), false);
    assert!(matches!(
        prepare(b, None, &["c1", "ws/c1"], window()),
        Err(Refusal::OtherMember { named, .. }) if named == "other/c1"
    ));
    // The same compute id under another workspace is another compute.
    let b = batch(&[(1, 1, submitted("other/c1", MS))], pos(1, 1), false);
    assert!(matches!(
        prepare(b, None, &["c1", "ws/c1"], window()),
        Err(Refusal::OtherMember { named, .. }) if named == "other/c1"
    ));
    Ok(())
}

#[test]
fn another_compute_in_the_usage_record_refuses_too() {
    let b = batch(&[(1, 1, progress("c1", "c9"))], pos(1, 1), false);
    assert!(matches!(
        prepare(b, None, &["c1"], window()),
        Err(Refusal::OtherMember { named, .. }) if named == "c9"
    ));
}

#[test]
fn another_compute_in_a_duplicate_still_refuses() {
    let b = batch(&[(1, 1, submitted("c2", MS))], pos(1, 1), false);
    assert!(matches!(
        prepare(b, Some(pos(4, 0)), &["c1"], window()),
        Err(Refusal::OtherMember { .. })
    ));
}

#[test]
fn records_out_of_order_or_past_through_are_refused() {
    let b = batch(
        &[(1, 2, submitted("c1", MS)), (1, 2, submitted("c1", MS))],
        pos(1, 2),
        false,
    );
    assert_eq!(
        prepare(b, None, &["c1"], window()),
        Err(Refusal::OutOfOrder { at: pos(1, 2) })
    );
    let b = batch(&[(2, 1, submitted("c1", MS))], pos(1, 9), false);
    assert_eq!(
        prepare(b, None, &["c1"], window()),
        Err(Refusal::OutOfOrder { at: pos(2, 1) })
    );
}

#[test]
fn unread_lines_are_counted_and_passed() -> Result<(), Refusal> {
    let b = batch(
        &[
            (1, 1, r#"{"schema":"krishiv.event.v2","x":1}"#.to_owned()),
            (1, 2, r#"{"schema":"other.thing"}"#.to_owned()),
            (
                1,
                3,
                r#"{"schema":"krishiv.event.v1","kind":"queued"}"#.to_owned(),
            ),
        ],
        pos(1, 3),
        false,
    );
    let p = prepare(b, None, &["c1"], window())?;
    assert!(p.records.is_empty());
    assert_eq!(p.counts.partial, 1);
    assert_eq!(p.counts.invalid, 2);
    assert_eq!(p.position, pos(1, 3));
    Ok(())
}

#[test]
fn the_window_leaves_out_old_and_far_ahead_records() -> Result<(), Refusal> {
    let w = Window {
        today: today(),
        oldest_kept: Some(date(2025, 12, 1)),
    };
    let b = batch(
        &[
            (1, 1, submitted("c1", MS - 3 * DAY_MS)),
            (1, 2, submitted("c1", MS - 2 * DAY_MS)),
            (1, 3, submitted("c1", MS + 7 * DAY_MS)),
            (1, 4, submitted("c1", MS + 8 * DAY_MS)),
            (1, 5, submitted("c1", i64::MAX)),
        ],
        pos(1, 5),
        false,
    );
    let p = prepare(b, None, &["c1"], w)?;
    assert_eq!(
        p.records.iter().map(|r| r.at).collect::<Vec<_>>(),
        [pos(1, 2), pos(1, 3)]
    );
    assert_eq!(p.counts.too_old, 1);
    assert_eq!(p.counts.clock_ahead, 1);
    assert_eq!(p.counts.invalid, 1);
    Ok(())
}

#[test]
fn an_empty_final_batch_sets_final_and_the_position() -> Result<(), Refusal> {
    let b = batch(&[], pos(4, 2), true);
    let p = prepare(b, Some(pos(4, 2)), &["c1"], window())?;
    assert!(p.records.is_empty() && p.final_batch);
    assert_eq!(p.position, pos(4, 2));
    Ok(())
}

#[test]
fn the_ingest_route_is_a_collector_only_compute_internal_entry() -> Result<(), String> {
    RouteTable::new(ingest_entries()).map_err(|p| format!("{p:?}"))?;
    assert_eq!(INGEST.path, "/internal/compute/v1/records:ingest");
    assert_eq!(INGEST.callers, &[CallerKind::Collector]);
    Ok(())
}
