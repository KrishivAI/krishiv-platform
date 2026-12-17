// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! For the crate's benchmarks only (`benches/result_page.rs`), not an API: the result page's conversion of one engine
//! batch (an Arrow IPC stream) to JSON rows, as [`super::ConnectEngine`] runs it for every page, without the engine
//! call around it. Hidden from the docs; nothing outside the benchmarks calls it.

use super::ResultTypes;
use super::rows;

/// Reads `ipc` and converts every row to its JSON values, as a page does. Returns the rows and the bytes of their
/// JSON text (what a page's byte limits count).
///
/// # Errors
/// The row error's text (a type name or what did not read, never a value) when a batch or row does not convert.
pub fn json_rows(ipc: &[u8], types: Option<&ResultTypes>) -> Result<(usize, u64), String> {
    let batch = rows::decode(ipc, types).map_err(|e| e.to_string())?;
    let (mut k, mut bytes) = (0, 0_u64);
    while let Some(row) = batch.row(k) {
        let (_, size) = row.map_err(|e| e.to_string())?;
        bytes = bytes.saturating_add(size);
        k += 1;
    }
    Ok((k, bytes))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    use arrow_schema::{Field, Schema};

    use super::json_rows;

    #[test]
    fn counts_every_row_and_its_json_bytes() -> Result<(), Box<dyn std::error::Error>> {
        let ids: ArrayRef = Arc::new(Int64Array::from(vec![1, 22]));
        let names: ArrayRef = Arc::new(StringArray::from(vec![Some("a"), None]));
        let schema = Arc::new(Schema::new(vec![
            Field::new("id", ids.data_type().clone(), false),
            Field::new("name", names.data_type().clone(), true),
        ]));
        let batch = RecordBatch::try_new(Arc::clone(&schema), vec![ids, names])?;
        let mut ipc = Vec::new();
        let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut ipc, &schema)?;
        writer.write(&batch)?;
        writer.finish()?;
        drop(writer);
        // `["1","a"]` and `["22",null]`: 64-bit integers are strings.
        assert_eq!(json_rows(&ipc, None)?, (2, 9 + 11));
        assert!(json_rows(b"not ipc", None).is_err());
        Ok(())
    }
}
