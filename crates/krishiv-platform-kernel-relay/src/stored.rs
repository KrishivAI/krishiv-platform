// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The object that keeps one person's outputs of one cell.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sql_output::{is_execution, is_source_hash};
use crate::{MAX_NOTEBOOK_BYTES, OutputError, RunState, SqlOutput};

/// The form of the stored object this release writes. A higher one is not read.
pub const STORED_FORMAT: u64 = 1;

/// A cell's stored outputs.
///
/// What a kernel stored names the kernel ([`StoredOutputs::kernel`]); a SQL cell's result has none, and only such an
/// object is written by the page or deleted without asking a kernel.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Raw", into = "Raw")]
pub struct StoredOutputs {
    /// The run: a statement's id, or the id of the kernel's `execute_request`.
    pub execution: String,
    /// The kernel and the place in its order; absent for a SQL cell.
    pub kernel: Option<KernelOrder>,
    /// The hash of the source the run had.
    pub source_hash: Option<String>,
    /// Where a SQL cell's run is; absent for a kernel's.
    pub state: Option<RunState>,
    /// The outputs, in nbformat's form.
    pub outputs: Vec<Value>,
    /// Outputs were lost while nobody was connected.
    pub lost: bool,
    /// The run had more than is kept.
    pub too_large: bool,
}

impl std::fmt::Debug for StoredOutputs {
    /// The number of outputs in place of them: results never reach a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredOutputs")
            .field("execution", &self.execution)
            .field("kernel", &self.kernel)
            .field("state", &self.state)
            .field("outputs", &self.outputs.len())
            .field("lost", &self.lost)
            .finish_non_exhaustive()
    }
}

/// Where a stored object is in the order of one kernel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KernelOrder {
    /// The kernel's id.
    pub kernel: String,
    /// The kernel's number in its notebook session: a label for the page, not an order.
    pub kernel_no: u64,
    /// The run's number in the kernel.
    pub exec_no: u64,
    /// The last message of the run the object covers.
    pub seq: u64,
}

/// The object as it is written.
#[derive(Clone, Serialize, Deserialize)]
struct Raw {
    format: u64,
    execution: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kernel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kernel_no: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exec_no: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state: Option<RunState>,
    outputs: Vec<Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    lost: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    too_large: bool,
}

impl StoredOutputs {
    /// Reads a stored object.
    ///
    /// # Errors
    /// [`OutputError::NewerFormat`] for an object of a later release, [`OutputError::Shape`] for one that is damaged.
    pub fn read(bytes: &[u8]) -> Result<Self, OutputError> {
        // The format first: a later release may have changed any other field.
        #[derive(Deserialize)]
        struct Format {
            format: u64,
        }
        let Format { format } =
            serde_json::from_slice(bytes).map_err(|e| OutputError::shape(&e))?;
        if format > STORED_FORMAT {
            return Err(OutputError::NewerFormat { format });
        }
        serde_json::from_slice(bytes).map_err(|e| OutputError::shape(&e))
    }

    /// The object's bytes.
    ///
    /// # Errors
    /// [`OutputError::Shape`] when an output cannot be written as JSON, which a parsed one always can.
    pub fn to_bytes(&self) -> Result<Vec<u8>, OutputError> {
        serde_json::to_vec(self).map_err(|e| OutputError::shape(&e))
    }
}

impl TryFrom<SqlOutput> for StoredOutputs {
    type Error = OutputError;

    fn try_from(sql: SqlOutput) -> Result<Self, OutputError> {
        let outputs = sql
            .outputs
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()
            .map_err(|e| OutputError::shape(&e))?;
        Ok(Self {
            execution: sql.execution,
            kernel: None,
            source_hash: Some(sql.source_hash),
            state: Some(sql.state),
            outputs,
            lost: false,
            too_large: sql.too_large,
        })
    }
}

impl TryFrom<Raw> for StoredOutputs {
    type Error = OutputError;

    fn try_from(raw: Raw) -> Result<Self, OutputError> {
        let kernel = match (raw.kernel, raw.kernel_no, raw.exec_no, raw.seq) {
            (None, None, None, None) => None,
            (Some(kernel), Some(kernel_no), Some(exec_no), Some(seq)) => Some(KernelOrder {
                kernel,
                kernel_no,
                exec_no,
                seq,
            }),
            _ => {
                return Err(OutputError::Rule(
                    "a stored output names a kernel only in part",
                ));
            }
        };
        if !is_execution(&raw.execution)
            || raw
                .source_hash
                .as_deref()
                .is_some_and(|h| !is_source_hash(h))
        {
            return Err(OutputError::Rule("a stored output does not name its run"));
        }
        Ok(Self {
            execution: raw.execution,
            kernel,
            source_hash: raw.source_hash,
            state: raw.state,
            outputs: raw.outputs,
            lost: raw.lost,
            too_large: raw.too_large,
        })
    }
}

impl From<StoredOutputs> for Raw {
    fn from(stored: StoredOutputs) -> Self {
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
            format: STORED_FORMAT,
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
        }
    }
}

/// Whether an object of `new` bytes fits a person's outputs of one notebook, which have `total` bytes now, `old` of
/// them in the object it replaces. An object that does not grow always fits, so a full notebook can still shrink.
#[must_use]
pub fn fits_notebook(total: u64, old: u64, new: u64) -> bool {
    new <= old || total.saturating_sub(old).saturating_add(new) <= MAX_NOTEBOOK_BYTES
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn hash() -> String {
        krishiv_notebook_format::source_hash("select 1")
    }

    #[test]
    fn a_sql_result_is_stored_without_a_kernel() -> Result<(), Box<dyn std::error::Error>> {
        let body = json!({"execution": "s1", "source_hash": hash(), "state": "done",
            "outputs": [{"output_type": "error", "ename": "E", "evalue": "m", "traceback": []}]});
        let stored = StoredOutputs::try_from(SqlOutput::parse(body.to_string().as_bytes())?)?;
        let bytes = stored.to_bytes()?;
        let mut expected = body;
        expected["format"] = json!(1);
        assert_eq!(serde_json::from_slice::<Value>(&bytes)?, expected);
        assert_eq!(StoredOutputs::read(&bytes)?, stored);
        Ok(())
    }

    #[test]
    fn a_kernels_object_keeps_its_order() -> Result<(), Box<dyn std::error::Error>> {
        let stored = StoredOutputs {
            execution: "m-1".into(),
            kernel: Some(KernelOrder {
                kernel: "k".into(),
                kernel_no: 2,
                exec_no: 7,
                seq: 0,
            }),
            source_hash: None,
            state: None,
            outputs: vec![json!({"output_type": "stream", "name": "stdout", "text": "x"})],
            lost: true,
            too_large: false,
        };
        assert_eq!(StoredOutputs::read(&stored.to_bytes()?)?, stored);
        Ok(())
    }

    #[test]
    fn a_damaged_or_newer_object_is_refused() {
        let read = |v: Value| StoredOutputs::read(v.to_string().as_bytes());
        assert_eq!(
            read(json!({"format": 2, "changed": []})),
            Err(OutputError::NewerFormat { format: 2 })
        );
        for damaged in [
            json!({"execution": "s", "outputs": []}),
            json!({"format": 1, "execution": "s", "outputs": [], "kernel": "k"}),
            json!({"format": 1, "execution": "", "outputs": []}),
            json!({"format": 1, "execution": "s", "outputs": [], "source_hash": "x"}),
        ] {
            assert!(
                matches!(read(damaged.clone()), Err(OutputError::Shape { .. })),
                "{damaged}"
            );
        }
    }

    #[test]
    fn the_notebooks_limit_counts_the_replaced_object_out() {
        assert!(fits_notebook(MAX_NOTEBOOK_BYTES, 10, 10));
        assert!(!fits_notebook(MAX_NOTEBOOK_BYTES, 10, 11));
        assert!(fits_notebook(2 * MAX_NOTEBOOK_BYTES, 10, 9));
        assert!(!fits_notebook(0, 0, u64::MAX));
    }
}
