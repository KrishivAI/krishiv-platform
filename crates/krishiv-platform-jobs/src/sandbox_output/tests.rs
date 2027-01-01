// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The output of a sandbox over a log in memory.

use krishiv_platform_sandbox_backend::OutputLine;
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;
use crate::outcome::End;
use crate::scheduler::AttemptKey;
use crate::scheduler::Holder;
use crate::task_log::TaskLog;
use crate::tests::log_memory::Memory;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn key() -> LogKey {
    LogKey {
        holder: Holder {
            org_id: Uuid::from_u128(1),
            workspace_id: Uuid::from_u128(2),
        },
        attempt: AttemptKey {
            run_id: Uuid::from_u128(3),
            task_key: "a".to_owned(),
            repair_pass: 0,
            attempt: 1,
        },
    }
}

fn piece(lines: &[&str], next: &str) -> OutputPiece {
    OutputPiece {
        lost: false,
        lines: lines
            .iter()
            .map(|text| OutputLine {
                at: Some(Timestamp::UNIX_EPOCH),
                text: text.as_bytes().to_vec(),
            })
            .collect(),
        next: OutputPlace(next.to_owned()),
    }
}

fn place(kept: &KeptOutput) -> Option<&str> {
    kept.place.as_ref().map(|place| place.0.as_str())
}

#[tokio::test]
async fn each_piece_goes_behind_the_last_and_the_log_says_how_far() -> TestResult {
    let store = Memory::default();
    let start = end_of(&store, &key()).await?;
    assert_eq!(start, KeptOutput::default());
    let first = append(&store, &key(), &start, &piece(&["a", "b"], "2")).await?;
    let first = first.ok_or("the log moved")?;
    assert_eq!(end_of(&store, &key()).await?, first);
    // Another manager is ahead: nothing is stored twice.
    assert_eq!(
        append(&store, &key(), &start, &piece(&["a"], "1")).await?,
        None
    );
    let second = append(&store, &key(), &first, &piece(&["c"], "3")).await?;
    assert_eq!(second, Some(end_of(&store, &key()).await?));
    assert_eq!(store.messages()?, ["a", "b", "c"]);

    let chunk = store.read(&key(), 0).await?;
    let lines: Vec<Value> = chunk
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(serde_json::from_slice)
        .collect::<Result<_, _>>()?;
    let line = |message: &str| json!({"time": "1970-01-01T00:00:00Z", "source": "task", "level": "info", "message": message});
    let mut last = line("b");
    last["place"] = json!("2");
    assert_eq!(lines, [line("a"), last]);
    Ok(())
}

#[tokio::test]
async fn a_loss_without_a_line_is_stored_with_its_place() -> TestResult {
    let store = Memory::default();
    let mut lost = piece(&[], "4");
    lost.lost = true;
    append(&store, &key(), &KeptOutput::default(), &lost).await?;
    assert_eq!(store.messages()?, [LOST]);
    assert_eq!(place(&end_of(&store, &key()).await?), Some("4"));
    Ok(())
}

#[tokio::test]
async fn an_answer_that_was_lost_stores_the_piece_once() -> TestResult {
    let store = Memory::default();
    store.lock().silent = 1;
    let start = KeptOutput::default();
    assert!(
        append(&store, &key(), &start, &piece(&["a"], "1"))
            .await
            .is_err()
    );
    let end = end_of(&store, &key()).await?;
    assert_eq!(place(&end), Some("1"));
    assert_eq!(store.messages()?, ["a"]);
    Ok(())
}

#[tokio::test]
async fn the_place_is_found_behind_the_closing_line_and_never_in_what_the_code_printed()
-> TestResult {
    let store = Memory::default();
    let printed = r#"{"source":"task","place":"9"}"#;
    let odd = OutputPiece {
        lost: true,
        lines: vec![OutputLine {
            at: None,
            text: [printed.as_bytes(), b"\xff\0"].concat(),
        }],
        next: OutputPlace("1".to_owned()),
    };
    append(&store, &key(), &KeptOutput::default(), &odd).await?;
    let log = TaskLog::new(Some(&store), key());
    log.close(&End::Succeeded, false, std::time::Duration::from_secs(1))
        .await;
    let end = end_of(&store, &key()).await?;
    assert_eq!((place(&end), end.full), (Some("1"), false));
    let messages = store.messages()?;
    assert_eq!(messages.len(), 3);
    assert_eq!(messages.first().map(String::as_str), Some(LOST));
    assert_eq!(messages.get(1), Some(&format!("{printed}\u{fffd}\0")));
    Ok(())
}

#[tokio::test]
async fn a_full_log_says_so_once_and_takes_no_more() -> TestResult {
    let store = Memory::default();
    store.lock().before = LOG_BYTES - 5;
    let start = end_of(&store, &key()).await?;
    assert!(!start.full);
    let cut = append(&store, &key(), &start, &piece(&["a"], "1")).await?;
    let cut = cut.ok_or("the log moved")?;
    assert!(cut.full && cut.place.is_none());
    assert_eq!(store.messages()?, [TOO_LARGE]);
    // A manager that comes later.
    let later = end_of(&store, &key()).await?;
    assert!(later.full);
    assert_eq!(
        append(&store, &key(), &later, &piece(&["b"], "2")).await?,
        Some(later)
    );
    assert_eq!(store.messages()?, [TOO_LARGE]);
    Ok(())
}

#[tokio::test]
async fn nothing_goes_behind_the_line_that_says_the_log_is_full() -> TestResult {
    let store = Memory::default();
    store.lock().before = LOG_BYTES - 5000;
    let start = end_of(&store, &key()).await?;
    // The piece has no room, but a closing line would have.
    let long = "x".repeat(6000);
    let cut = append(&store, &key(), &start, &piece(&[&long], "1")).await?;
    let cut = cut.ok_or("the log moved")?;
    assert!(cut.full && cut.at < LOG_BYTES - 1000);
    for _ in 0..2 {
        let log = TaskLog::new(Some(&store), key());
        log.close(&End::Succeeded, false, std::time::Duration::from_secs(1))
            .await;
    }
    assert_eq!(store.messages()?, [TOO_LARGE]);
    Ok(())
}
