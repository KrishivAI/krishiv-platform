// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

use std::collections::HashMap;
use std::time::Duration;

use krishiv_platform_engine_client::fake::{self, Fake, Op};
use krishiv_platform_engine_client::proto::{OPERATION_STATE_CANCELLED, OPERATION_STATE_SUCCEEDED};
use krishiv_platform_engine_client::{CallError, EngineClient, TlsMaterial};
use uuid::Uuid;

use crate::statement_api::PAGE_WAIT;

use super::page::{Filling, Stop};
use super::{
    CLIENT_IDLE, ConnectEngine, Instant, Kept, Mutex, NoAnswer, PageLimits, PageRead, Progress,
    ResultTypes, RowError, StatementEngine, Submission, Target, cached, lock,
};

const KEEP: Duration = Duration::from_millis(50);
const LIFE: Duration = Duration::from_secs(2);
const WAIT: Duration = Duration::from_millis(300);

async fn running() -> Result<(Fake, ConnectEngine, Target), Box<dyn std::error::Error>> {
    running_waiting(WAIT).await
}

/// [`running`] with the engine's page wait `wait`.
async fn running_waiting(
    wait: Duration,
) -> Result<(Fake, ConnectEngine, Target), Box<dyn std::error::Error>> {
    let (fake, address) = fake::serve().await?;
    let target = Target {
        member_id: Uuid::now_v7(),
        address: address.to_string(),
        principal: Uuid::now_v7(),
        session_id: Uuid::now_v7(),
        operation_id: Uuid::now_v7(),
        mode: krishiv_platform_engine_client::SessionMode::Read,
        engine_handle: None,
        act_as: None,
    };
    let engine = ConnectEngine::with(None, None, KEEP, LIFE, wait);
    let submission = Submission {
        target: target.clone(),
        text: "RUNNING".to_owned(),
        catalog: None,
        schema: None,
        parameters: Default::default(),
        trace: None,
    };
    engine.submit(&submission).await?;
    Ok((fake, engine, target))
}

fn set(fake: &Fake, target: &Target, state: i32) {
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.state = state;
    }
}

#[tokio::test]
async fn a_result_lives_from_its_end_however_long_ago_its_last_use()
-> Result<(), Box<dyn std::error::Error>> {
    let (fake, engine, target) = running().await?;
    tokio::time::sleep(LIFE * 2).await;
    set(&fake, &target, OPERATION_STATE_SUCCEEDED);
    tokio::time::sleep(KEEP * 3).await;
    assert!(lock(&engine.0.kept).contains_key(&target.operation_id));
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await?,
        Progress::Succeeded { row_count: None }
    );
    // Then the keep ends by itself, and leaves the session to the row's removal.
    for _ in 0..100 {
        if lock(&engine.0.kept).is_empty() {
            break;
        }
        tokio::time::sleep(KEEP).await;
    }
    assert!(lock(&engine.0.kept).is_empty());
    assert!(fake.lock().released_sessions.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_cancel_on_the_engines_side_is_answered_as_one() -> Result<(), Box<dyn std::error::Error>>
{
    let (fake, engine, target) = running().await?;
    set(&fake, &target, OPERATION_STATE_CANCELLED);
    tokio::time::sleep(KEEP * 4).await;
    assert!(lock(&engine.0.kept).is_empty());
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await?,
        Progress::Cancelled
    );
    Ok(())
}

#[tokio::test]
async fn a_keep_that_is_always_refused_ends() -> Result<(), Box<dyn std::error::Error>> {
    let (fake, engine, target) = running().await?;
    fake.lock().refuse_status = true;
    tokio::time::sleep(KEEP * 3).await;
    assert!(
        lock(&engine.0.kept).contains_key(&target.operation_id),
        "not yet"
    );
    tokio::time::sleep(LIFE * 2).await;
    assert!(lock(&engine.0.kept).is_empty());
    Ok(())
}

#[test]
fn a_keep_ends_unless_used_since_and_never_another_tasks() {
    let engine = ConnectEngine::with(None, None, KEEP, LIFE, WAIT);
    let target = Target {
        member_id: Uuid::nil(),
        address: "127.0.0.1:1".to_owned(),
        principal: Uuid::nil(),
        session_id: Uuid::nil(),
        operation_id: Uuid::nil(),
        mode: krishiv_platform_engine_client::SessionMode::Read,
        engine_handle: None,
        act_as: None,
    };
    let read = Kept {
        task: Uuid::now_v7(),
        used: Instant::now(),
        ended: None,
    };
    let used = Kept {
        used: read.used + KEEP,
        ..read
    };
    let insert = |k| lock(&engine.0.kept).insert(target.operation_id, k);
    insert(used);
    assert!(!engine.end_keep(&target, read), "used since the read");
    assert!(engine.end_keep(&target, used));
    assert!(lock(&engine.0.kept).is_empty());
    let other = Kept {
        task: Uuid::now_v7(),
        ..used
    };
    insert(other);
    assert!(engine.end_keep(&target, read), "the old task ends");
    assert!(
        !lock(&engine.0.kept).is_empty(),
        "the new one's entry stays"
    );
}

#[tokio::test(start_paused = true)]
async fn a_keep_whose_client_cannot_be_built_ends() {
    let source: super::TlsSource = std::sync::Arc::new(|_| Ok(material("not PEM")));
    let engine = ConnectEngine::with(Some(source), None, KEEP, LIFE, WAIT);
    engine.keep(&Target {
        member_id: Uuid::nil(),
        address: "127.0.0.1:1".to_owned(),
        principal: Uuid::nil(),
        session_id: Uuid::nil(),
        operation_id: Uuid::nil(),
        mode: krishiv_platform_engine_client::SessionMode::Read,
        engine_handle: None,
        act_as: None,
    });
    tokio::time::sleep(LIFE / 2).await;
    assert!(!lock(&engine.0.kept).is_empty());
    tokio::time::sleep(LIFE).await;
    assert!(lock(&engine.0.kept).is_empty());
}

#[tokio::test]
async fn the_source_is_asked_for_the_targets_member_and_its_refusal_is_the_answer() {
    let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&asked);
    let source: super::TlsSource = std::sync::Arc::new(move |member| {
        lock(&seen).push(member);
        Err(NoAnswer("no program certificate".into()))
    });
    let engine = ConnectEngine::with(Some(source), None, KEEP, LIFE, WAIT);
    let member = Uuid::new_v4();
    let target = Target {
        member_id: member,
        address: "127.0.0.1:1".to_owned(),
        principal: Uuid::nil(),
        session_id: Uuid::nil(),
        operation_id: Uuid::nil(),
        mode: krishiv_platform_engine_client::SessionMode::Read,
        engine_handle: None,
        act_as: None,
    };
    let answer = engine.cancel(&target).await;
    assert_eq!(
        answer,
        Err(NoAnswer("no program certificate".into())),
        "no call is made without the material"
    );
    assert_eq!(*lock(&asked), vec![member]);
    assert!(lock(&engine.0.clients).is_empty(), "no client was built");
}

fn material(cert: &str) -> TlsMaterial {
    TlsMaterial {
        ca_pem: String::new(),
        cert_pem: cert.to_owned(),
        key_pem: String::new().into(),
        domain: "member".to_owned(),
    }
}

#[tokio::test(start_paused = true)]
async fn renewed_material_replaces_a_client_and_an_idle_one_is_dropped() -> Result<(), CallError> {
    let built = std::cell::Cell::new(0);
    let mut clients = HashMap::new();
    let get = |clients: &mut HashMap<_, _>, address: &str, cert: &str| {
        cached(clients, address, Some(material(cert)), |tls| {
            assert!(tls.is_some_and(|t| t.cert_pem == cert));
            built.set(built.get() + 1);
            EngineClient::connect_lazy("127.0.0.1:1", None)
        })
        .map(|_| built.get())
    };
    assert_eq!(get(&mut clients, "a", "old")?, 1);
    assert_eq!(get(&mut clients, "a", "old")?, 1, "the cached one");
    assert_eq!(get(&mut clients, "a", "new")?, 2, "renewed");
    assert_eq!(get(&mut clients, "a", "new")?, 2);
    tokio::time::advance(CLIENT_IDLE / 2).await;
    assert_eq!(get(&mut clients, "b", "new")?, 3);
    assert_eq!(clients.len(), 2);
    tokio::time::advance(CLIENT_IDLE / 2).await;
    assert_eq!(get(&mut clients, "b", "new")?, 3);
    assert!(!clients.contains_key("a"), "idle");
    Ok(())
}

/// One engine batch: an IPC stream of `n` rows, `id` from `first`, `text` `"x"` repeated `width` times.
fn batch(first: i64, n: i64, width: usize) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    use arrow_schema::{DataType, Field, Schema};
    let schema = std::sync::Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, false),
        Field::new("text", DataType::Utf8, true),
    ]));
    let ids: ArrayRef = std::sync::Arc::new(Int64Array::from_iter_values(first..first + n));
    let texts: ArrayRef = std::sync::Arc::new(StringArray::from_iter_values(
        (0..n).map(|_| "x".repeat(width)),
    ));
    let batch = RecordBatch::try_new(std::sync::Arc::clone(&schema), vec![ids, texts])?;
    let mut out = Vec::new();
    let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut out, &schema)?;
    writer.write(&batch)?;
    writer.finish()?;
    drop(writer);
    Ok(out)
}

/// A succeeded operation whose responses are these batches (`(first id, rows, text width)`), then the end.
async fn result(
    batches: &[(i64, i64, usize)],
) -> Result<(Fake, ConnectEngine, Target), Box<dyn std::error::Error>> {
    use krishiv_platform_engine_client::proto::{ArrowBatch, ExecutePlanResponse, ResultComplete};
    let (fake, engine, target) = running().await?;
    let mut responses = Vec::new();
    for (k, (first, n, width)) in batches.iter().enumerate() {
        responses.push(ExecutePlanResponse {
            response_id: format!("r{k}"),
            arrow_batch: Some(ArrowBatch {
                row_count: *n,
                data: batch(*first, *n, *width)?,
                start_offset: None,
            }),
            ..ExecutePlanResponse::default()
        });
    }
    responses.push(ExecutePlanResponse {
        response_id: "end".to_owned(),
        result_complete: Some(ResultComplete {}),
        ..ExecutePlanResponse::default()
    });
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.state = OPERATION_STATE_SUCCEEDED;
        op.responses = responses;
    }
    Ok((fake, engine, target))
}

const ROWS_2: PageLimits = PageLimits {
    rows: 2,
    bytes: 1 << 20,
    row_bytes: 2 << 20,
    wait: PAGE_WAIT,
};

fn ids(read: &PageRead) -> (Vec<String>, Option<String>) {
    match read {
        PageRead::Page(p) => (
            p.rows
                .iter()
                .map(|r| r.first().map(ToString::to_string).unwrap_or_default())
                .collect(),
            p.next_cursor.clone(),
        ),
        other => (vec![format!("{other:?}")], None),
    }
}

/// The rows from the cursor `next` to the end of the result. A full page sees the end only when its response is
/// there already, so a test follows the cursors and never asserts that a full page names none.
async fn rest(
    engine: &ConnectEngine,
    target: &Target,
    mut next: Option<String>,
    limits: PageLimits,
) -> Result<Vec<String>, NoAnswer> {
    let mut all = Vec::new();
    for _ in 0..10 {
        let Some(cursor) = next else {
            return Ok(all);
        };
        let (rows, after) = ids(&engine.page(target, Some(&cursor), None, limits).await?);
        all.extend(rows);
        next = after;
    }
    Err(NoAnswer("the cursors do not end".into()))
}

#[tokio::test]
async fn pages_are_cut_on_row_boundaries_inside_batches_and_can_be_read_again()
-> Result<(), Box<dyn std::error::Error>> {
    let (_fake, engine, target) = result(&[(0, 3, 1), (3, 3, 1)]).await?;
    let first = engine.page(&target, None, None, ROWS_2).await?;
    let PageRead::Page(page) = &first else {
        return Err(format!("{first:?}").into());
    };
    assert_eq!(
        page.columns
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str(), c.nullable))
            .collect::<Vec<_>>(),
        [("id", "bigint", false), ("text", "string", true)]
    );
    assert_eq!(
        page.rows[0],
        [serde_json::json!("0"), serde_json::json!("x")]
    );
    assert!(!page.oversized_row);
    let (rows, next) = ids(&first);
    assert_eq!(
        (rows, next.as_deref()),
        (vec!["\"0\"".into(), "\"1\"".into()], Some("2."))
    );
    let second = engine.page(&target, next.as_deref(), None, ROWS_2).await?;
    let (rows, next2) = ids(&second);
    assert_eq!(
        (rows, next2.as_deref()),
        (vec!["\"2\"".into(), "\"3\"".into()], Some("1.r0"))
    );
    assert_eq!(
        engine.page(&target, next.as_deref(), None, ROWS_2).await?,
        second,
        "read again"
    );
    assert_eq!(
        rest(&engine, &target, next2, ROWS_2).await?,
        ["\"4\"", "\"5\""],
        "the cursors end with the result"
    );
    Ok(())
}

#[tokio::test]
async fn pages_cut_at_batch_ends_pass_an_empty_batch_and_end()
-> Result<(), Box<dyn std::error::Error>> {
    let (_fake, engine, target) = result(&[(0, 2, 1), (2, 0, 1), (2, 2, 1)]).await?;
    let (rows, next) = ids(&engine.page(&target, None, None, ROWS_2).await?);
    assert_eq!(rows, ["\"0\"", "\"1\""]);
    assert_eq!(
        rest(&engine, &target, next, ROWS_2).await?,
        ["\"2\"", "\"3\""],
        "the empty batch adds no row"
    );
    Ok(())
}

#[test]
fn a_full_page_converts_no_row_of_the_next_one() -> Result<(), Box<dyn std::error::Error>> {
    use arrow_array::{ArrayRef, RecordBatch, TimestampMicrosecondArray};
    let times: ArrayRef =
        std::sync::Arc::new(TimestampMicrosecondArray::from(vec![0, 1, i64::MAX]));
    let batch = RecordBatch::try_from_iter([("t", times)])?;
    let mut data = Vec::new();
    let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut data, &batch.schema())?;
    writer.write(&batch)?;
    writer.finish()?;
    drop(writer);
    let mut page = Filling::default();
    assert_eq!(page.take(&data, None, 0, ROWS_2), Ok(Some(Stop::Full(2))));
    assert_eq!(page.rows.len(), 2, "the rows before the one it cannot show");
    let next = Filling::default().take(&data, None, 2, ROWS_2);
    assert!(matches!(next, Err(RowError::NotShown(_))), "{next:?}");
    Ok(())
}

#[test]
fn a_page_is_full_once_its_smallest_row_does_not_fit() {
    let column = |name: &str| super::super::engine::Column {
        name: name.to_owned(),
        type_name: "int".to_owned(),
        nullable: true,
    };
    // The smallest row of two columns is `[1,2]`.
    let page = |bytes| Filling {
        columns: Some(vec![column("a"), column("b")]),
        rows: vec![vec![]],
        bytes,
        oversized_row: false,
        arrow: Vec::new(),
    };
    let limits = PageLimits {
        rows: 10,
        bytes: 100,
        row_bytes: 100,
        wait: PAGE_WAIT,
    };
    assert!(!page(95).full(limits));
    assert!(page(96).full(limits));
    assert!(!Filling::default().full(PageLimits { bytes: 0, ..limits }));
}

#[tokio::test]
async fn an_attach_the_engine_stalls_does_not_hold_back_the_rows_read()
-> Result<(), Box<dyn std::error::Error>> {
    let (fake, engine, target) = result(&[(0, 1, 1), (1, 1, 1)]).await?;
    {
        // The first stream ends after `r0`; the attach after it is never answered.
        let mut st = fake.lock();
        st.stalled_after = Some("r0".to_owned());
        if let Some(op) = st.ops.get_mut(&target.operation_id.to_string()) {
            op.responses.truncate(1);
        }
    }
    let limits = PageLimits { rows: 10, ..ROWS_2 };
    let read = engine.page(&target, None, None, limits);
    let (rows, next) = ids(&tokio::time::timeout(Duration::from_secs(30), read).await??);
    assert_eq!(
        (rows, next.as_deref()),
        (vec!["\"0\"".to_owned()], Some("0.r0"))
    );
    Ok(())
}

#[tokio::test]
async fn a_row_over_the_page_bytes_is_a_page_alone_and_one_over_the_row_limit_is_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let limits = PageLimits {
        rows: 100,
        bytes: 100,
        row_bytes: 1000,
        wait: PAGE_WAIT,
    };
    let (_fake, engine, target) =
        result(&[(0, 1, 10), (1, 1, 500), (2, 1, 10), (3, 1, 2000)]).await?;
    let (rows, next) = ids(&engine.page(&target, None, None, limits).await?);
    assert_eq!((rows.len(), next.as_deref()), (1, Some("0.r0")));
    let big = engine.page(&target, next.as_deref(), None, limits).await?;
    let PageRead::Page(page) = &big else {
        return Err(format!("{big:?}").into());
    };
    assert!(page.oversized_row);
    assert_eq!(
        (page.rows.len(), page.next_cursor.as_deref()),
        (1, Some("0.r1"))
    );
    let (rows, next) = ids(&engine.page(&target, Some("0.r1"), None, limits).await?);
    assert_eq!(
        (rows.len(), next.as_deref()),
        (1, Some("0.r2")),
        "stops before the huge row"
    );
    assert!(matches!(
        engine.page(&target, next.as_deref(), None, limits).await?,
        PageRead::RowTooLarge { bytes } if bytes > 2000
    ));
    Ok(())
}

#[tokio::test]
async fn a_result_the_engine_no_longer_holds_is_gone() -> Result<(), Box<dyn std::error::Error>> {
    let (fake, engine, target) = result(&[(0, 3, 1)]).await?;
    assert_eq!(
        engine
            .page(&target, Some("0.nowhere"), None, ROWS_2)
            .await?,
        PageRead::Gone
    );
    assert_eq!(
        engine.page(&target, Some("not ours"), None, ROWS_2).await?,
        PageRead::Gone
    );
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.released = true;
    }
    assert_eq!(
        engine.page(&target, None, None, ROWS_2).await?,
        PageRead::Gone
    );
    Ok(())
}

#[tokio::test]
async fn pages_read_forward_within_the_response_budget_and_an_earlier_one_dropped_is_position_gone()
-> Result<(), Box<dyn std::error::Error>> {
    // Twenty responses of one 1 MiB row each, under the engine's 10 MiB retry buffer.
    let batches: Vec<_> = (0..20).map(|k| (k, 1, 1 << 20)).collect();
    let (fake, engine, target) = result(&batches).await?;
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.retry_buffer = Some(10 << 20);
    }
    let limits = PageLimits {
        rows: 10_000,
        bytes: 64 << 20,
        row_bytes: 2 << 20,
        wait: PAGE_WAIT,
    };
    let (rows, next) = ids(&engine.page(&target, None, None, limits).await?);
    assert_eq!(
        (rows.len(), next.as_deref()),
        (4, Some("0.r3")),
        "a page stops at the budget, not at its rows or bytes"
    );
    let second = engine.page(&target, next.as_deref(), None, limits).await?;
    let (rows, next2) = ids(&second);
    assert_eq!(
        (rows, next2.as_deref()),
        (
            vec![
                "\"4\"".into(),
                "\"5\"".into(),
                "\"6\"".into(),
                "\"7\"".into()
            ],
            Some("0.r7")
        )
    );
    let third = engine.page(&target, next2.as_deref(), None, limits).await?;
    assert_eq!(ids(&third).0.len(), 4);
    assert_eq!(
        engine.page(&target, next2.as_deref(), None, limits).await?,
        third,
        "the last page is read again"
    );
    assert_eq!(
        engine.page(&target, None, None, limits).await?,
        PageRead::PositionGone,
        "the first page's responses were dropped"
    );
    Ok(())
}

#[tokio::test]
async fn a_running_statements_page_answers_the_rows_it_has_after_the_wait()
-> Result<(), Box<dyn std::error::Error>> {
    use krishiv_platform_engine_client::proto::{ArrowBatch, ExecutePlanResponse, ResultComplete};
    let response = |id: &str, first: i64, n: i64| -> Result<_, Box<dyn std::error::Error>> {
        Ok(ExecutePlanResponse {
            response_id: id.to_owned(),
            arrow_batch: Some(ArrowBatch {
                row_count: n,
                data: batch(first, n, 1)?,
                start_offset: None,
            }),
            ..ExecutePlanResponse::default()
        })
    };
    let (fake, engine, target) = running().await?;
    let op_id = target.operation_id.to_string();
    let edit = |f: &mut dyn FnMut(&mut Op)| {
        if let Some(op) = fake.lock().ops.get_mut(&op_id) {
            f(op);
        }
    };
    edit(&mut |op| {
        op.open = true;
        op.responses.clear();
    });
    let limits = PageLimits {
        rows: 10_000,
        bytes: 64 << 20,
        row_bytes: 2 << 20,
        wait: PAGE_WAIT,
    };
    let started = Instant::now();
    let (rows, next) = ids(&engine.page(&target, None, None, limits).await?);
    assert_eq!(
        (rows.len(), next.as_deref()),
        (0, Some("0.")),
        "nothing yet"
    );
    assert!(started.elapsed() >= WAIT, "it waited for a response");

    let first = response("r0", 0, 2)?;
    edit(&mut |op| op.responses.push(first.clone()));
    let (rows, next) = ids(&engine.page(&target, next.as_deref(), None, limits).await?);
    assert_eq!(
        (rows.len(), next.as_deref()),
        (2, Some("0.r0")),
        "the rows so far, the next page after them"
    );

    let second = response("r1", 2, 1)?;
    edit(&mut |op| {
        op.responses.push(second.clone());
        op.responses.push(ExecutePlanResponse {
            response_id: "end".to_owned(),
            result_complete: Some(ResultComplete {}),
            ..ExecutePlanResponse::default()
        });
        op.state = OPERATION_STATE_SUCCEEDED;
    });
    let (rows, next) = ids(&engine.page(&target, next.as_deref(), None, limits).await?);
    assert_eq!((rows, next), (vec!["\"2\"".to_owned()], None), "the end");
    Ok(())
}

#[tokio::test]
async fn a_finished_results_page_does_not_wait() -> Result<(), Box<dyn std::error::Error>> {
    use krishiv_platform_engine_client::proto::{ExecutePlanResponse, ResultComplete};
    // A long wait, so a slow runner cannot pass the bound: only a page that waits for nothing does.
    let (fake, engine, target) = open_after_one_batch_waiting(1, Duration::from_secs(120)).await?;
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.responses.push(ExecutePlanResponse {
            response_id: "end".to_owned(),
            result_complete: Some(ResultComplete {}),
            ..ExecutePlanResponse::default()
        });
    }
    let limits = PageLimits { rows: 10, ..ROWS_2 };
    let read = engine.page(&target, None, None, limits);
    let (rows, next) = ids(&tokio::time::timeout(Duration::from_secs(60), read).await??);
    assert_eq!((rows, next), (vec!["\"0\"".to_owned()], None));
    Ok(())
}

/// An open stream whose operation answered `r0` (`n` rows) and runs on.
async fn open_after_one_batch(
    n: i64,
) -> Result<(Fake, ConnectEngine, Target), Box<dyn std::error::Error>> {
    open_after_one_batch_waiting(n, WAIT).await
}

/// [`open_after_one_batch`] with the engine's page wait `wait`.
async fn open_after_one_batch_waiting(
    n: i64,
    wait: Duration,
) -> Result<(Fake, ConnectEngine, Target), Box<dyn std::error::Error>> {
    use krishiv_platform_engine_client::proto::{ArrowBatch, ExecutePlanResponse};
    let (fake, engine, target) = running_waiting(wait).await?;
    let r0 = ExecutePlanResponse {
        response_id: "r0".to_owned(),
        arrow_batch: Some(ArrowBatch {
            row_count: n,
            data: batch(0, n, 1)?,
            start_offset: None,
        }),
        ..ExecutePlanResponse::default()
    };
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.open = true;
        op.responses = vec![r0];
    }
    Ok((fake, engine, target))
}

#[tokio::test]
async fn a_page_full_at_a_batch_end_answers_without_waiting_for_the_next()
-> Result<(), Box<dyn std::error::Error>> {
    // A long wait, so a slow runner cannot pass the bound: only a page that waits for nothing does.
    let (fake, engine, target) = open_after_one_batch_waiting(2, Duration::from_secs(30)).await?;
    let started = Instant::now();
    let (rows, next) = ids(&engine.page(&target, None, None, ROWS_2).await?);
    assert_eq!((rows.len(), next.as_deref()), (2, Some("0.r0")));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a full page waited {:?}",
        started.elapsed()
    );

    // A batch that is ready when the page is full is the next page's: answered at once, read by the next.
    drop((fake, engine));
    let (fake, engine, target) = open_after_one_batch_waiting(2, Duration::from_secs(30)).await?;
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        let mut r1 = op.responses[0].clone();
        r1.response_id = "r1".to_owned();
        if let Some(b) = r1.arrow_batch.as_mut() {
            b.data = batch(2, 2, 1)?;
        }
        op.responses.push(r1);
    }
    let started = Instant::now();
    let (rows, next) = ids(&engine.page(&target, None, None, ROWS_2).await?);
    assert_eq!((rows.len(), next.as_deref()), (2, Some("0.r0")));
    let (rows, _) = ids(&engine.page(&target, next.as_deref(), None, ROWS_2).await?);
    assert_eq!(rows.len(), 2, "the next page reads the ready batch");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a full page waited {:?}",
        started.elapsed()
    );
    Ok(())
}

#[tokio::test]
async fn an_operation_that_fails_while_its_pages_are_read_is_ended_not_no_answer()
-> Result<(), Box<dyn std::error::Error>> {
    let (fake, engine, target) = open_after_one_batch(2).await?;
    let (rows, next) = ids(&engine.page(&target, None, None, ROWS_2).await?);
    assert_eq!((rows.len(), next.as_deref()), (2, Some("0.r0")));
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.error = Some(("DIVIDE_BY_ZERO".to_owned(), "22012".to_owned()));
        op.open = false;
    }
    assert_eq!(
        engine.page(&target, next.as_deref(), None, ROWS_2).await?,
        PageRead::Ended("DIVIDE_BY_ZERO".to_owned())
    );
    Ok(())
}

#[tokio::test]
async fn a_batch_that_is_not_arrow_is_no_answer() -> Result<(), Box<dyn std::error::Error>> {
    let (fake, engine, target) = result(&[(0, 1, 1)]).await?;
    if let Some(b) = fake
        .lock()
        .ops
        .get_mut(&target.operation_id.to_string())
        .and_then(|op| op.responses.first_mut())
        .and_then(|r| r.arrow_batch.as_mut())
    {
        b.data = vec![1, 2, 3];
    }
    let answer = engine.page(&target, None, None, ROWS_2).await;
    assert!(
        matches!(&answer, Err(NoAnswer(m)) if m.as_str().contains("not an Arrow IPC stream")),
        "{answer:?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_first_page_reads_the_results_types_and_later_pages_use_the_kept_ones()
-> Result<(), Box<dyn std::error::Error>> {
    use krishiv_platform_engine_client::proto::{
        DataType, ExecutePlanResponse, StringType, StructField, StructType,
    };
    let (fake, engine, target) = result(&[(0, 2, 1), (2, 2, 1)]).await?;
    let field = |name: &str, collation: &str| StructField {
        name: name.to_owned(),
        data_type: Some(Box::new(DataType {
            string: Some(StringType {
                collation: collation.to_owned(),
            }),
            ..DataType::default()
        })),
    };
    let schema = DataType {
        r#struct: Some(StructType {
            fields: vec![field("id", ""), field("text", "UTF8_LCASE")],
        }),
        ..DataType::default()
    };
    let expected = ResultTypes::of(&schema);
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.responses.insert(
            0,
            ExecutePlanResponse {
                response_id: "schema".to_owned(),
                schema: Some(schema),
                ..ExecutePlanResponse::default()
            },
        );
    }
    let type_of = |read: &PageRead| match read {
        PageRead::Page(p) => (
            p.columns.get(1).map(|c| c.type_name.clone()),
            p.types.clone(),
        ),
        _ => (None, None),
    };
    let first = engine.page(&target, None, None, ROWS_2).await?;
    assert_eq!(
        type_of(&first),
        (
            Some("string collate UTF8_LCASE".to_owned()),
            Some(expected.clone())
        )
    );
    let (_, next) = ids(&first);
    // A later page starts past the schema: without the kept types its columns read as their Arrow types.
    let bare = engine.page(&target, next.as_deref(), None, ROWS_2).await?;
    assert_eq!(type_of(&bare), (Some("string".to_owned()), None));
    let kept = engine
        .page(&target, next.as_deref(), Some(&expected), ROWS_2)
        .await?;
    assert_eq!(
        type_of(&kept),
        (Some("string collate UTF8_LCASE".to_owned()), None)
    );
    Ok(())
}

#[tokio::test]
async fn a_type_the_page_does_not_show_is_named_not_no_answer()
-> Result<(), Box<dyn std::error::Error>> {
    use arrow_array::types::IntervalDayTime;
    use arrow_array::{ArrayRef, IntervalDayTimeArray, RecordBatch};
    let (fake, engine, target) = result(&[(0, 1, 1)]).await?;
    let a: ArrayRef =
        std::sync::Arc::new(IntervalDayTimeArray::from(vec![IntervalDayTime::new(1, 2)]));
    let batch = RecordBatch::try_from_iter([("i", a)])?;
    let mut data = Vec::new();
    let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut data, &batch.schema())?;
    writer.write(&batch)?;
    writer.finish()?;
    drop(writer);
    if let Some(b) = fake
        .lock()
        .ops
        .get_mut(&target.operation_id.to_string())
        .and_then(|op| op.responses.first_mut())
        .and_then(|r| r.arrow_batch.as_mut())
    {
        b.data = data;
    }
    let answer = engine.page(&target, None, None, ROWS_2).await?;
    assert!(
        matches!(&answer, PageRead::NotShown(m) if m.as_str().contains("Interval(DayTime)")),
        "{answer:?}"
    );
    Ok(())
}

/// The response ids the reattaches resumed after (a keep's attach, from the start, is not one).
fn resumes(fake: &Fake) -> Vec<String> {
    fake.lock().reattaches.iter().flatten().cloned().collect()
}

/// Sets the error each attach of the operation ends with, after its first response.
fn fail_attaches(fake: &Fake, target: &Target, class: &str) {
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.error = Some((class.to_owned(), "HY000".to_owned()));
    }
}

#[tokio::test]
async fn a_disconnected_stream_is_attached_again_from_its_last_response()
-> Result<(), Box<dyn std::error::Error>> {
    let (fake, engine, target) = result(&[(0, 1, 1), (1, 1, 1)]).await?;
    fail_attaches(&fake, &target, "INVALID_CURSOR.DISCONNECTED");
    let limits = PageLimits { rows: 10, ..ROWS_2 };
    assert_eq!(
        ids(&engine.page(&target, None, None, limits).await?),
        (vec!["\"0\"".into(), "\"1\"".into()], None)
    );
    assert_eq!(
        resumes(&fake),
        ["r0", "r1"],
        "each attach resumes after the last batch read"
    );
    Ok(())
}

#[tokio::test]
async fn a_stream_that_keeps_breaking_or_ending_early_is_no_answer_a_lost_one_gone_an_error_ended()
-> Result<(), Box<dyn std::error::Error>> {
    let limits = PageLimits { rows: 10, ..ROWS_2 };
    let five = [(0, 1, 1), (1, 1, 1), (2, 1, 1), (3, 1, 1), (4, 1, 1)];
    let (fake, engine, target) = result(&five).await?;
    fail_attaches(&fake, &target, "INVALID_CURSOR.DISCONNECTED");
    let answer = engine.page(&target, None, None, limits).await;
    assert!(matches!(answer, Err(NoAnswer(_))), "{answer:?}");
    assert_eq!(
        resumes(&fake),
        ["r0", "r1", "r2"],
        "four attaches, then no answer"
    );

    let (fake, engine, target) = result(&[(0, 1, 1), (1, 1, 1)]).await?;
    // The operation's own error is an answer: the route asks its end.
    fail_attaches(&fake, &target, "DIVIDE_BY_ZERO");
    assert_eq!(
        engine.page(&target, None, None, limits).await?,
        PageRead::Ended("DIVIDE_BY_ZERO".to_owned())
    );

    let (fake, engine, target) = result(&[(0, 1, 1), (1, 1, 1)]).await?;
    fail_attaches(&fake, &target, "INVALID_HANDLE.OPERATION_NOT_FOUND");
    assert_eq!(
        engine.page(&target, None, None, limits).await?,
        PageRead::Gone
    );

    let (fake, engine, target) = result(&[(0, 1, 1)]).await?;
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.responses.pop();
    }
    let answer = engine.page(&target, None, None, limits).await;
    assert!(
        matches!(&answer, Err(NoAnswer(m)) if m.as_str().contains("before its end")),
        "{answer:?}"
    );
    assert_eq!(
        resumes(&fake),
        ["r0", "r0", "r0"],
        "four attaches, then no answer"
    );
    Ok(())
}
