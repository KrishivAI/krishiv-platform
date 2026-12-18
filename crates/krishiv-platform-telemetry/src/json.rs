// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The log writer: one JSON object per line with the fields of [`LOG_FIELDS`], in that order.
//!
//! A line takes only listed fields. Fields of a span reach every line logged inside it, an inner span's over an
//! outer's and the call site's over both. An event or a span of a crate that is not ours (a driver that logs its
//! statements) gives neither a message nor a field: its line says when, how bad and where, with our context.
//! A text is written only as [`field_text`] allows, so a value that may hold content, an error's message with `%`
//! or `?` included, is written as its length. An error passed as an error value is not written at all.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};

use krishiv_platform_types::log::{FieldSource, LOG_FIELDS, field_text, log_field};
use serde_json::Value;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

/// The programs of ours whose crate name does not start with `krishiv_platform`.
const PROGRAMS: &[&str] = &[
    "platformd",
    "krishiv_collector",
    "krishiv_dataplane",
    "krishiv_operator",
    "krishiv_router",
    "krishiv_sandboxd",
];

/// Whether a target (a module path) is in a crate of ours, whose call sites the log check reads.
fn is_ours(target: &str) -> bool {
    let root = target.split("::").next().unwrap_or(target);
    root.starts_with("krishiv_platform") || PROGRAMS.contains(&root)
}

/// The listed fields of a span or an event, and its message.
#[derive(Debug, Default)]
struct Fields {
    listed: BTreeMap<&'static str, Value>,
    message: Option<String>,
}

impl Fields {
    fn put(&mut self, field: &Field, value: Value) {
        // The writer's own fields cannot be set by a call site.
        if let Some(listed) = log_field(field.name())
            && listed.source != FieldSource::Line
        {
            let value = match value {
                Value::String(text) => Value::from(field_text(listed.name, &text).into_owned()),
                other => other,
            };
            self.listed.insert(listed.name, value);
        }
    }
}

impl Visit for Fields {
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, Value::from(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, Value::from(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.put(field, Value::from(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, Value::from(value));
    }

    fn record_bytes(&mut self, _: &Field, _: &[u8]) {}

    fn record_error(&mut self, _: &Field, _: &(dyn std::error::Error + 'static)) {}

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            self.put(field, Value::from(format!("{value:?}")));
        }
    }
}

/// How many lines [`JsonLines::queued`] holds for its writer thread before it drops new ones.
pub const QUEUED_LINES: usize = 4_096;

/// A `tracing` layer that writes each event as one JSON line.
pub struct JsonLines {
    sink: Sink,
}

enum Sink {
    /// Written in the caller's thread (an in-memory buffer, a test).
    Direct(Mutex<Box<dyn Write + Send>>),
    /// Handed to the writer thread without waiting; dropped and counted when the queue is full.
    Queued {
        lines: SyncSender<String>,
        dropped: Arc<AtomicU64>,
    },
}

impl JsonLines {
    /// A layer that writes to `out` in the logging thread. For an output that never blocks (a buffer); a pipe or
    /// a terminal takes [`JsonLines::queued`].
    #[must_use]
    pub fn new(out: impl Write + Send + 'static) -> Self {
        Self {
            sink: Sink::Direct(Mutex::new(Box::new(out))),
        }
    }

    /// A layer whose lines a thread of its own writes to `out`, so a logging thread never waits for the output:
    /// when the reader of a pipe stops draining it, a request logging an error must not hold a runtime worker.
    /// At most `capacity` lines wait; past that a line is dropped, and the writer says how many in a `warn` line
    /// once the output drains again. Lines still queued when the process exits are lost. When the thread cannot be
    /// started the layer writes in the logging thread, as [`JsonLines::new`].
    #[must_use]
    pub fn queued(out: impl Write + Send + 'static, capacity: usize) -> Self {
        let (lines, queue) = std::sync::mpsc::sync_channel::<String>(capacity.max(1));
        let dropped = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&dropped);
        let mut out: Box<dyn Write + Send> = Box::new(out);
        let spawned = std::thread::Builder::new()
            .name(String::from("krishiv-log-writer"))
            .spawn(move || writer(&queue, &counter, &mut out));
        match spawned {
            Ok(_) => Self {
                sink: Sink::Queued { lines, dropped },
            },
            // The closure, and `out` with it, went with the failed spawn: write to standard error directly.
            Err(_) => Self::new(io::stderr()),
        }
    }

    fn write(&self, line: String) {
        match &self.sink {
            Sink::Direct(out) => {
                let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
                // A log that cannot be written has nowhere to say so.
                let _: io::Result<()> = out.write_all(line.as_bytes()).and_then(|()| out.flush());
            }
            Sink::Queued { lines, dropped } => match lines.try_send(line) {
                Ok(()) | Err(TrySendError::Disconnected(_)) => {}
                Err(TrySendError::Full(_)) => {
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
            },
        }
    }
}

/// The writer thread of [`JsonLines::queued`]: writes each line, then reports the lines dropped meanwhile.
fn writer(queue: &Receiver<String>, dropped: &AtomicU64, out: &mut Box<dyn Write + Send>) {
    while let Ok(line) = queue.recv() {
        // A log that cannot be written has nowhere to say so.
        let _: io::Result<()> = out.write_all(line.as_bytes()).and_then(|()| out.flush());
        let lost = dropped.swap(0, Ordering::Relaxed);
        if lost > 0 {
            let _: io::Result<()> = out
                .write_all(dropped_line(lost).as_bytes())
                .and_then(|()| out.flush());
        }
    }
}

/// The line that reports `lost` dropped lines.
fn dropped_line(lost: u64) -> String {
    let mut line = String::new();
    member(
        &mut line,
        "ts",
        &Value::from(jiff::Timestamp::now().to_string()),
    );
    member(&mut line, "level", &Value::from("warn"));
    member(&mut line, "target", &Value::from(module_path!()));
    member(
        &mut line,
        "msg",
        &Value::from(format!(
            "{lost} log lines were dropped: the log output did not drain"
        )),
    );
    line.push_str("}\n");
    line
}

impl fmt::Debug for JsonLines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JsonLines")
    }
}

/// Appends `"name":value` to an object being written.
fn member(line: &mut String, name: &str, value: &Value) {
    line.push(if line.is_empty() { '{' } else { ',' });
    // A name is lower-case letters, underscores and dots (the list's test), so it needs no escaping.
    line.push('"');
    line.push_str(name);
    line.push_str("\":");
    line.push_str(&value.to_string());
}

impl<S> Layer<S> for JsonLines
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        if !is_ours(attributes.metadata().target()) {
            return;
        }
        let Some(span) = context.span(id) else {
            return;
        };
        let mut fields = Fields::default();
        attributes.record(&mut fields);
        span.extensions_mut().insert(fields);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, context: Context<'_, S>) {
        if let Some(span) = context.span(id)
            && let Some(fields) = span.extensions_mut().get_mut::<Fields>()
        {
            values.record(fields);
        }
    }

    fn on_event(&self, event: &Event<'_>, context: Context<'_, S>) {
        let metadata = event.metadata();
        let mut listed = BTreeMap::new();
        for span in context
            .event_scope(event)
            .into_iter()
            .flat_map(|scope| scope.from_root())
        {
            if let Some(fields) = span.extensions().get::<Fields>() {
                listed.extend(fields.listed.clone());
            }
        }
        let mut own = Fields::default();
        if is_ours(metadata.target()) {
            event.record(&mut own);
        }
        listed.extend(own.listed);

        let mut line = String::new();
        let now = jiff::Timestamp::now().to_string();
        member(&mut line, "ts", &Value::from(now));
        let level = metadata.level().as_str().to_ascii_lowercase();
        member(&mut line, "level", &Value::from(level));
        member(&mut line, "target", &Value::from(metadata.target()));
        if let Some(message) = own.message {
            member(&mut line, "msg", &Value::from(message));
        }
        for field in LOG_FIELDS {
            if let Some(value) = listed.get(field.name) {
                member(&mut line, field.name, value);
            }
        }
        line.push_str("}\n");
        self.write(line);
    }
}

/// Why [`init`] did not install the log.
#[derive(Debug, thiserror::Error)]
#[error("the log is installed already")]
pub struct InitError(#[from] tracing::subscriber::SetGlobalDefaultError);

/// Installs the log of a program: JSON lines on standard error, at `level` and above, written by a thread of their
/// own ([`JsonLines::queued`]), so a stalled reader of standard error never blocks a request.
///
/// # Errors
/// [`InitError`] when the process has a global subscriber already.
pub fn init(level: LevelFilter) -> Result<(), InitError> {
    let subscriber = tracing_subscriber::registry()
        .with(level)
        .with(JsonLines::queued(io::stderr(), QUEUED_LINES));
    tracing::subscriber::set_global_default(subscriber)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use krishiv_platform_types::log::{Cause, Content, ContentKind};
    use tracing::{debug, error, info, info_span, warn};

    use super::*;

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The lines `run` logs at `info` and above.
    fn lines(run: impl FnOnce()) -> Result<Vec<String>, std::string::FromUtf8Error> {
        let buffer = Buffer::default();
        let subscriber = tracing_subscriber::registry()
            .with(LevelFilter::INFO)
            .with(JsonLines::new(buffer.clone()));
        tracing::subscriber::with_default(subscriber, run);
        let bytes = buffer
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Ok(String::from_utf8(bytes)?
            .lines()
            .map(str::to_owned)
            .collect())
    }

    /// The line without its time, which no test knows.
    fn after_time(line: &str) -> &str {
        line.find("\"level\"").map_or("", |at| &line[at..])
    }

    #[test]
    fn a_line_has_the_fields_in_the_lists_order() -> Result<(), Box<dyn std::error::Error>> {
        let got = lines(|| info!(code = "not_found", org_id = "org_1", "a request failed"))?;
        assert_eq!(got.len(), 1, "{got:?}");
        // `\u{7d}` is the closing brace: the store's call_sites test counts braces to find this module's end.
        assert_eq!(
            after_time(&got[0]),
            "\"level\":\"info\",\"target\":\"krishiv_platform_telemetry::json::tests\",\
             \"msg\":\"a request failed\",\"org_id\":\"org_1\",\"code\":\"not_found\"\u{7d}"
        );
        let parsed: Value = serde_json::from_str(&got[0])?;
        let ts = parsed["ts"].as_str().ok_or("no ts")?;
        assert!(ts.parse::<jiff::Timestamp>().is_ok(), "{ts}");
        Ok(())
    }

    #[test]
    fn span_fields_reach_the_lines_inside_inner_over_outer()
    -> Result<(), Box<dyn std::error::Error>> {
        let got = lines(|| {
            let outer = info_span!(
                "request",
                trace_id = "t1",
                org_id = "org_1",
                compute_id = tracing::field::Empty
            );
            let _outer = outer.enter();
            let inner = info_span!("call", span_id = "s1", org_id = "org_2", unlisted = "x");
            inner.in_scope(|| info!("inside"));
            outer.record("compute_id", "cmp_1");
            warn!(org_id = "org_3", "the call site wins");
        })?;
        let first: Value = serde_json::from_str(&got[0])?;
        assert_eq!(first["trace_id"], "t1");
        assert_eq!(first["span_id"], "s1");
        assert_eq!(first["org_id"], "org_2");
        assert!(first.get("unlisted").is_none(), "{}", got[0]);
        assert!(first.get("compute_id").is_none(), "{}", got[0]);
        let second: Value = serde_json::from_str(&got[1])?;
        assert_eq!(second["level"], "warn");
        assert_eq!(second["org_id"], "org_3");
        assert_eq!(second["compute_id"], "cmp_1");
        assert!(second.get("span_id").is_none(), "{}", got[1]);
        Ok(())
    }

    #[test]
    fn only_listed_fields_and_no_content_or_error_is_written()
    -> Result<(), Box<dyn std::error::Error>> {
        let got = lines(|| {
            let query = Content::new(ContentKind::QueryText, "select 'hunter2'");
            let failure = io::Error::other("key (name)=(hunter2) exists");
            error!(
                query = %query,
                password = "hunter2",
                code = &failure as &(dyn std::error::Error + 'static),
                class = %query,
                level = "hunter2",
                msg = "hunter2",
                "a statement failed"
            );
            debug!("below the level");
        })?;
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(!got[0].contains("hunter2"), "{}", got[0]);
        let line: Value = serde_json::from_str(&got[0])?;
        assert_eq!(line["level"], "error");
        assert_eq!(line["msg"], "a statement failed");
        assert_eq!(line["class"], "<query_text, 16 bytes>");
        Ok(())
    }

    #[test]
    fn a_text_that_may_hold_content_is_written_as_its_length()
    -> Result<(), Box<dyn std::error::Error>> {
        let got = lines(|| {
            let failure = io::Error::other("key (name)=(hunter2) exists");
            let value = vec!["hunter2"];
            let cause = Cause::new("database: ").words("protocol error");
            let span = info_span!("request", client_request_id = "a hunter2");
            let _span = span.enter();
            warn!(code = %failure, class = ?value, cause = %failure, "failed");
            warn!(cause = %cause, class = ?Some("hunter2"), code = "not_found", "failed");
        })?;
        assert!(got.iter().all(|line| !line.contains("hunter2")), "{got:?}");
        let first: Value = serde_json::from_str(&got[0])?;
        assert_eq!(first["code"], "<text, 27 bytes>");
        assert_eq!(first["cause"], "<text, 27 bytes>");
        assert_eq!(first["class"], "<text, 11 bytes>");
        assert_eq!(first["client_request_id"], "<text, 9 bytes>");
        let second: Value = serde_json::from_str(&got[1])?;
        assert_eq!(second["cause"], "database: protocol error");
        assert_eq!(second["code"], "not_found");
        Ok(())
    }

    #[test]
    fn every_program_of_the_workspace_is_ours() -> Result<(), Box<dyn std::error::Error>> {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut programs = 0;
        for entry in std::fs::read_dir(crates)? {
            let entry = entry?;
            let source = entry.path().join("src");
            if source.join("main.rs").exists() || source.join("bin").exists() {
                let name = entry.file_name().to_string_lossy().replace('-', "_");
                assert!(is_ours(&name), "add `{name}` to `PROGRAMS`");
                programs += 1;
            }
        }
        assert!(programs > 0, "no program found");
        Ok(())
    }

    #[test]
    fn another_crates_line_has_no_message_and_no_fields_but_our_context()
    -> Result<(), Box<dyn std::error::Error>> {
        let got = lines(|| {
            let ours = info_span!("request", trace_id = "t1");
            let _ours = ours.enter();
            let theirs = info_span!(target: "sqlx::query", "query", org_id = "hunter2");
            theirs.in_scope(|| {
                warn!(target: "sqlx::query", code = "hunter2", "select 'hunter2'");
            });
        })?;
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            after_time(&got[0]),
            "\"level\":\"warn\",\"target\":\"sqlx::query\",\"trace_id\":\"t1\"\u{7d}"
        );
        Ok(())
    }

    #[test]
    fn a_value_is_escaped_and_numbers_stay_numbers() -> Result<(), Box<dyn std::error::Error>> {
        let got = lines(|| {
            let cause = Cause::new("a\"b\nc");
            info!(cause = %cause, code = 7_u64, "text with \"quotes\"");
        })?;
        assert_eq!(got.len(), 1, "one line: {got:?}");
        let line: Value = serde_json::from_str(&got[0])?;
        assert_eq!(line["cause"], "a\"b\nc");
        assert_eq!(line["code"], 7);
        assert_eq!(line["msg"], "text with \"quotes\"");
        Ok(())
    }

    #[test]
    fn our_crates_are_told_by_the_first_part_of_the_target() {
        for ours in [
            "platformd",
            "krishiv_platform_api::respond",
            "krishiv_router",
        ] {
            assert!(is_ours(ours), "{ours}");
        }
        for theirs in ["sqlx::query", "hyper", "platformd_helper", "krishiv_jose"] {
            assert!(!is_ours(theirs), "{theirs}");
        }
    }

    /// An output that hands each write to the test, and can hold its first write until the test releases it.
    struct Gate {
        written: std::sync::mpsc::Sender<String>,
        hold: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    }

    impl Write for Gate {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if let Some((entered, release)) = self.hold.take() {
                let _ = entered.send(());
                let _ = release.recv();
            }
            let _ = self
                .written
                .send(String::from_utf8_lossy(bytes).into_owned());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    const WAIT: std::time::Duration = std::time::Duration::from_secs(10);

    #[test]
    fn queued_lines_reach_the_output_in_order() -> Result<(), std::sync::mpsc::RecvTimeoutError> {
        let (written, seen) = std::sync::mpsc::channel();
        let layer = JsonLines::queued(
            Gate {
                written,
                hold: None,
            },
            8,
        );
        for n in 0..5 {
            layer.write(format!("{n}\n"));
        }
        for n in 0..5 {
            assert_eq!(seen.recv_timeout(WAIT)?, format!("{n}\n"));
        }
        Ok(())
    }

    #[test]
    fn a_stalled_output_drops_new_lines_and_reports_them_once_it_drains()
    -> Result<(), std::sync::mpsc::RecvTimeoutError> {
        let (written, seen) = std::sync::mpsc::channel();
        let (entered, has_entered) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let layer = JsonLines::queued(
            Gate {
                written,
                hold: Some((entered, released)),
            },
            2,
        );
        layer.write(String::from("1\n"));
        has_entered.recv_timeout(WAIT)?;
        // The writer is stuck in line 1: two lines wait, two more are dropped, and no call blocks.
        for n in 2..=5 {
            layer.write(format!("{n}\n"));
        }
        let _ = release.send(());
        assert_eq!(seen.recv_timeout(WAIT)?, "1\n");
        let notice = seen.recv_timeout(WAIT)?;
        assert!(notice.contains(r#""level":"warn""#), "{notice}");
        assert!(notice.contains("2 log lines were dropped"), "{notice}");
        assert_eq!(seen.recv_timeout(WAIT)?, "2\n");
        assert_eq!(seen.recv_timeout(WAIT)?, "3\n");
        assert!(
            seen.recv_timeout(std::time::Duration::from_millis(200))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn init_installs_once() {
        // No other test sets a global subscriber, and the lines go to standard error.
        assert!(init(LevelFilter::ERROR).is_ok());
        assert_eq!(
            init(LevelFilter::ERROR).err().map(|e| e.to_string()),
            Some("the log is installed already".to_owned())
        );
    }
}
