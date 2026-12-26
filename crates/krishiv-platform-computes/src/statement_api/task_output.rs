// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a job task keeps of its query's result: the columns and the first rows, up to the limits the task names.
//! The rows are read as a result page reads them ([`rows::decode`]); batches past the limits are only counted.

use krishiv_platform_api::task_session::{Capture, Captured, CapturedColumn, EngineAnswer};
use krishiv_platform_engine_client::proto;

use super::rows::{self, ResultTypes};

/// One query's result as it arrives.
pub(super) struct Collector {
    capture: Capture,
    types: Option<ResultTypes>,
    kept: Captured,
    /// Why nothing is kept.
    failed: Option<String>,
}

impl Collector {
    pub(super) fn new(capture: Capture) -> Self {
        Self {
            capture,
            types: None,
            kept: Captured::default(),
            failed: None,
        }
    }

    /// One response's schema and batch.
    pub(super) async fn take(
        &mut self,
        schema: Option<&proto::DataType>,
        batch: Option<proto::ArrowBatch>,
    ) {
        if let Some(schema) = schema {
            self.types = Some(ResultTypes::of(schema));
        }
        let Some(batch) = batch else {
            return;
        };
        let rows = u64::try_from(batch.row_count).unwrap_or(0);
        self.kept.row_count = self.kept.row_count.saturating_add(rows);
        if self.failed.is_some() || self.kept.truncated {
            return;
        }
        let (mut kept, types, capture) = (
            std::mem::take(&mut self.kept),
            self.types.clone(),
            self.capture,
        );
        // Decoding and converting rows is CPU work: off the async workers.
        let done = tokio::task::spawn_blocking(move || {
            let end = keep(&mut kept, &batch.data, types.as_ref(), capture);
            (kept, end)
        })
        .await;
        match done {
            Ok((kept, end)) => {
                self.kept = kept;
                self.failed = end.err();
            }
            Err(_) => self.failed = Some("the rows' conversion did not finish".to_owned()),
        }
    }

    /// The answer of a statement that succeeded.
    pub(super) fn answer(self) -> EngineAnswer {
        match self.failed {
            Some(reason) => EngineAnswer::NotCaptured(reason),
            None => EngineAnswer::Captured(Box::new(self.kept)),
        }
    }
}

/// Adds the rows of one batch to `kept` while both limits allow.
fn keep(
    kept: &mut Captured,
    ipc: &[u8],
    types: Option<&ResultTypes>,
    capture: Capture,
) -> Result<(), String> {
    let batch = rows::decode(ipc, types).map_err(|e| e.to_string())?;
    if kept.columns.is_empty() {
        // Names and types come on top of the rows' bytes, so they have a limit of their own.
        let named: usize = batch
            .columns
            .iter()
            .map(|c| c.name.len() + c.type_name.len())
            .sum();
        if u64::try_from(named).unwrap_or(u64::MAX) > capture.max_bytes {
            return Err("the column names and types are too large to keep".to_owned());
        }
        kept.columns = batch
            .columns
            .iter()
            .map(|c| CapturedColumn {
                name: c.name.clone(),
                type_name: c.type_name.clone(),
            })
            .collect();
    }
    for k in 0..batch.len() {
        if kept.rows.len() >= capture.max_rows {
            kept.truncated = true;
            break;
        }
        let Some(row) = batch.row(k) else {
            break;
        };
        let (values, size) = row.map_err(|e| e.to_string())?;
        let bytes = kept.bytes.saturating_add(size);
        if bytes > capture.max_bytes {
            kept.truncated = true;
            break;
        }
        kept.bytes = bytes;
        kept.rows.push(values);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow_array::{ArrayRef, RecordBatch, StringArray};

    use super::*;

    fn strings(rows: usize, width: usize) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let column: ArrayRef = Arc::new(StringArray::from(vec!["x".repeat(width); rows]));
        let batch = RecordBatch::try_from_iter([("c", column)])?;
        let mut out = Vec::new();
        let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut out, &batch.schema())?;
        writer.write(&batch)?;
        writer.finish()?;
        drop(writer);
        Ok(out)
    }

    #[test]
    fn rows_stop_at_the_first_limit_and_say_they_are_cut() -> Result<(), Box<dyn std::error::Error>>
    {
        let capture = Capture {
            max_rows: 100,
            max_bytes: 1 << 20,
        };
        let mut all = Captured::default();
        keep(&mut all, &strings(100, 1)?, None, capture)?;
        assert_eq!((all.rows.len(), all.truncated), (100, false));

        let mut many = Captured::default();
        keep(&mut many, &strings(101, 1)?, None, capture)?;
        assert_eq!((many.rows.len(), many.truncated), (100, true));
        assert_eq!(many.columns.len(), 1);

        // Two rows of 600 KiB do not both fit in 1 MiB.
        let mut wide = Captured::default();
        keep(&mut wide, &strings(2, 600 * 1024)?, None, capture)?;
        assert_eq!((wide.rows.len(), wide.truncated), (1, true));
        assert!(wide.bytes <= capture.max_bytes);

        // A column name over the limit keeps nothing.
        let narrow = Capture {
            max_rows: 100,
            max_bytes: 3,
        };
        assert!(keep(&mut Captured::default(), &strings(1, 1)?, None, narrow).is_err());
        Ok(())
    }
}
