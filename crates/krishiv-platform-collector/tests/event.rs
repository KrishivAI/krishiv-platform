// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The `krishiv.event.v1` reader against the golden lines and the major rule.

use krishiv_platform_collector::event::{
    Body, ParseError, Parsed, QueryEvent, UsageKind, parse_line,
};

const GOLDEN: &str = include_str!("golden/v1.jsonl");

fn v1(line: &str) -> Result<QueryEvent, String> {
    match parse_line(line) {
        Ok(Parsed::V1(e)) => Ok(*e),
        other => Err(format!("not v1: {other:?}")),
    }
}

#[test]
fn every_golden_kind_parses() -> Result<(), String> {
    let kinds: Vec<&str> = GOLDEN
        .lines()
        .map(|l| {
            Ok(match v1(l)?.body {
                Body::Submitted { .. } => "submitted",
                Body::Queued => "queued",
                Body::Started { .. } => "started",
                Body::Progress { .. } => "progress",
                Body::Finished { .. } => "finished",
                Body::Cancelled { .. } => "cancelled",
            })
        })
        .collect::<Result<_, String>>()?;
    assert_eq!(
        kinds,
        [
            "submitted",
            "queued",
            "started",
            "progress",
            "finished",
            "cancelled"
        ]
    );
    Ok(())
}

#[test]
fn fields_land_where_the_engine_put_them() -> Result<(), String> {
    let lines: Vec<&str> = GOLDEN.lines().collect();
    let sub = v1(lines[0])?;
    assert_eq!(
        (sub.minor, sub.seq, sub.emitted_at_ms),
        (1, 0, 1_764_800_000_000)
    );
    assert_eq!(sub.query.query_id, "q1");
    assert_eq!(sub.query.tags.get("job").map(String::as_str), Some("j1"));
    assert_eq!(sub.query.trace_id.as_deref(), Some("t1"));
    assert_eq!(
        sub.body,
        Body::Submitted {
            statement_class: Some("query".into()),
            text: Some("SELECT 1".into())
        }
    );
    let Body::Finished {
        state,
        usage,
        error_class,
        ..
    } = v1(lines[4])?.body
    else {
        return Err("finished".into());
    };
    assert_eq!((state.as_str(), error_class), ("succeeded", None));
    assert_eq!(
        (
            usage.kind,
            usage.record_id.seq,
            usage.cpu_ns,
            usage.bytes_written
        ),
        (UsageKind::Final, 3, Some(900), None)
    );
    let Body::Progress { usage } = v1(lines[3])?.body else {
        return Err("progress".into());
    };
    assert_eq!(usage.kind, UsageKind::Progress);
    Ok(())
}

#[test]
fn a_later_minor_with_new_fields_still_parses() -> Result<(), String> {
    let line = GOLDEN.lines().next().unwrap_or_default().replacen(
        "\"minor\":1",
        "\"minor\":7,\"added_later\":[1]",
        1,
    );
    assert_eq!(v1(&line)?.minor, 7);
    Ok(())
}

#[test]
fn an_unknown_major_is_partial_never_parsed() {
    let got = parse_line(r#"{"schema":"krishiv.event.v2","kind":"submitted","whatever":1}"#);
    assert!(
        matches!(got, Ok(Parsed::Partial { ref schema }) if schema == "krishiv.event.v2"),
        "{got:?}"
    );
}

#[test]
fn not_an_engine_event_is_an_error() {
    for (line, want) in [
        ("not json", "no schema"),
        (r#"{"kind":"queued"}"#, "no schema"),
        (r#"{"schema":"other.v1"}"#, "not an engine event"),
        (r#"{"schema":"krishiv.event.vx"}"#, "not an engine event"),
        (r#"{"schema":"krishiv.event.v"}"#, "not an engine event"),
        (
            r#"{"schema":"krishiv.event.v1","kind":"queued"}"#,
            "does not parse",
        ),
    ] {
        let err = parse_line(line)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains(want), "{line}: {err}");
    }
    assert!(matches!(parse_line("{}"), Err(ParseError::NoSchema(_))));
}
