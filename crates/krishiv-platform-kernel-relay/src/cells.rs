// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The answer that lists the stored outputs of a notebook's cells.

use krishiv_notebook_format::CellId;
use serde::Serialize;
use serde_json::Value;

use crate::{RunState, StoredOutputs, UnreadableOutput};

/// The answer of `GET …/outputs`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct CellOutputs {
    /// One entry per cell that has something stored.
    pub cells: Vec<CellOutput>,
    /// The cells whose object this release cannot read: damaged, or written by a later one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unreadable: Vec<UnreadableOutput>,
}

/// One cell's stored outputs, with the version that the next write of them names.
#[derive(Clone, PartialEq, Serialize)]
pub struct CellOutput {
    /// The cell.
    pub cell_id: String,
    /// The run: a statement's id, or the id of the kernel's `execute_request`.
    pub execution: String,
    /// The kernel's id; absent for a SQL cell, as are the next three.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    /// The kernel's number in its notebook session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_no: Option<u64>,
    /// The run's number in the kernel.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exec_no: Option<u64>,
    /// The last message of the run that the outputs cover.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// The hash of the source the run had.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_hash: Option<String>,
    /// Where a SQL cell's run is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<RunState>,
    /// The outputs.
    pub outputs: Vec<Value>,
    /// Outputs were lost while nobody was connected.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lost: bool,
    /// The run had more than is kept.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub too_large: bool,
    /// The object's version.
    pub object_version: String,
}

impl std::fmt::Debug for CellOutput {
    /// The number of outputs in place of them: results never reach a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CellOutput")
            .field("cell_id", &self.cell_id)
            .field("execution", &self.execution)
            .field("state", &self.state)
            .field("outputs", &self.outputs.len())
            .finish_non_exhaustive()
    }
}

impl CellOutput {
    /// The entry for a stored object.
    #[must_use]
    pub fn new(cell: &CellId, stored: StoredOutputs, object_version: String) -> Self {
        let (kernel, kernel_no, exec_no, seq) = match stored.kernel {
            Some(k) => (
                Some(k.kernel),
                Some(k.kernel_no),
                Some(k.exec_no),
                Some(k.seq),
            ),
            None => (None, None, None, None),
        };
        Self {
            cell_id: cell.as_str().to_owned(),
            execution: stored.execution,
            kernel,
            kernel_no,
            exec_no,
            seq,
            source_hash: stored.source_hash,
            state: stored.state,
            outputs: stored.outputs,
            lost: stored.lost,
            too_large: stored.too_large,
            object_version,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::KernelOrder;

    #[test]
    fn a_kernels_entry_has_its_order_and_a_sql_cells_has_none()
    -> Result<(), Box<dyn std::error::Error>> {
        let cell = CellId::parse("c1").ok_or("a cell id")?;
        let mut stored = StoredOutputs {
            execution: "e1".into(),
            kernel: None,
            source_hash: None,
            state: None,
            outputs: Vec::new(),
            lost: false,
            too_large: false,
        };
        let sql = CellOutput::new(&cell, stored.clone(), "v1".into());
        assert_eq!(
            serde_json::to_value(sql)?,
            json!({"cell_id": "c1", "execution": "e1", "outputs": [], "object_version": "v1"})
        );
        stored.kernel = Some(KernelOrder {
            kernel: "k".into(),
            kernel_no: 2,
            exec_no: 5,
            seq: 9,
        });
        stored.lost = true;
        assert_eq!(
            serde_json::to_value(CellOutput::new(&cell, stored, "v2".into()))?,
            json!({
                "cell_id": "c1", "execution": "e1", "kernel": "k", "kernel_no": 2, "exec_no": 5, "seq": 9,
                "outputs": [], "lost": true, "object_version": "v2"
            })
        );
        Ok(())
    }
}
