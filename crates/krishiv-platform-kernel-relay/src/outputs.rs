// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Writing, reading and clearing one person's stored outputs of one notebook.
//!
//! An [`OutputStore`] is already bound to one person and one file: `platformd` builds that place from the ticket, so
//! nothing here takes a person's id or a path, and a cell is only ever a checked [`CellId`].

use std::future::Future;
use std::pin::Pin;

use krishiv_notebook_format::CellId;

use crate::{
    CellOutput, CellOutputs, KernelOrder, MAX_BODY_BYTES, OutputError, SqlOutput, StoredOutputs,
    WriteCondition, fits_notebook,
};

/// What an [`OutputStore`] answers with.
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// The objects with one person's outputs of one notebook, one object per cell.
pub trait OutputStore: Send + Sync {
    /// Every object there is.
    fn list(&self) -> StoreFuture<'_, Vec<StoredEntry>>;

    /// One cell's object, or `None`.
    fn read<'a>(&'a self, cell: &'a CellId) -> StoreFuture<'a, Option<StoredObject>>;

    /// Writes one cell's object if `condition` holds, decided by the storage in the same step, and answers its new
    /// version. A failed condition is [`StoreError::Condition`].
    fn write<'a>(
        &'a self,
        cell: &'a CellId,
        bytes: Vec<u8>,
        condition: &'a WriteCondition,
    ) -> StoreFuture<'a, String>;

    /// Deletes one cell's object if it still has `version`. An object that is gone already is a success; one with
    /// another version is [`StoreError::Condition`].
    fn delete<'a>(&'a self, cell: &'a CellId, version: &'a str) -> StoreFuture<'a, ()>;
}

/// One object of a listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredEntry {
    /// The cell.
    pub cell: CellId,
    /// The object's size.
    pub bytes: u64,
}

/// One object as it was read.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredObject {
    /// Its content.
    pub bytes: Vec<u8>,
    /// Its version.
    pub version: String,
}

impl std::fmt::Debug for StoredObject {
    /// Without the content, which is a person's data.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredObject")
            .field("bytes", &self.bytes.len())
            .field("version", &self.version)
            .finish()
    }
}

/// Why a store did not do what it was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// The object is not as the condition says. Nothing changed.
    #[error("the stored outputs changed since they were read")]
    Condition,
    /// The storage, or the right to use it, cannot be had now. A write may have happened.
    #[error("the storage of the outputs does not answer")]
    Unavailable,
}

/// Why outputs were not written, read or cleared.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum OutputsError {
    /// The output itself is refused, or a stored one cannot be read.
    #[error(transparent)]
    Output(#[from] OutputError),
    /// The person's outputs of this notebook are at [`crate::MAX_NOTEBOOK_BYTES`].
    #[error("the stored outputs of this notebook have reached their limit")]
    NotebookFull,
    /// The cell still runs, or its output changed while it was being cleared.
    #[error("the cell is running")]
    CellRunning,
    /// The store's own answer.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Stores a SQL cell's result, as the page sent it, and answers the object's new version.
///
/// The notebook's limit is checked against a listing just before the write. Two tabs that write different cells at the
/// same moment can therefore end above it by one cell each; the next write that adds bytes is refused.
///
/// # Errors
/// [`OutputsError::Output`] for a body that is refused, [`OutputsError::NotebookFull`] at the notebook's limit, and
/// [`StoreError::Condition`] when another run wrote first.
pub async fn write_sql_output(
    store: &dyn OutputStore,
    cell: &CellId,
    body: &[u8],
    condition: &WriteCondition,
) -> Result<String, OutputsError> {
    let bytes = StoredOutputs::try_from(SqlOutput::parse(body)?)?.to_bytes()?;
    // A number can be written longer than it came (`1e15`), and what is stored must be readable again.
    if bytes.len() > MAX_BODY_BYTES {
        return Err(OutputError::OutputsTooLarge.into());
    }
    let (mut total, mut old) = (0_u64, 0);
    for entry in store.list().await? {
        total = total.saturating_add(entry.bytes);
        if entry.cell == *cell {
            old = entry.bytes;
        }
    }
    let new = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if !fits_notebook(total, old, new) {
        return Err(OutputsError::NotebookFull);
    }
    Ok(store.write(cell, bytes, condition).await?)
}

/// Reads the stored outputs of one cell, or of every cell that has some.
///
/// An object that is damaged or of a later release does not hide the others: the answer names it in
/// [`CellOutputs::unreadable`] with its version, so that the next run can still replace it.
///
/// # Errors
/// [`OutputsError::Store`] when the storage does not answer.
pub async fn read_outputs(
    store: &dyn OutputStore,
    cell: Option<&CellId>,
) -> Result<CellOutputs, OutputsError> {
    let mut answer = CellOutputs::default();
    for cell in cells(store, cell).await? {
        // Cleared since the listing.
        let Some(object) = store.read(&cell).await? else {
            continue;
        };
        match StoredOutputs::read(&object.bytes) {
            Ok(stored) => answer
                .cells
                .push(CellOutput::new(&cell, stored, object.version)),
            Err(_) => answer.unreadable.push(UnreadableOutput {
                cell_id: cell.as_str().to_owned(),
                object_version: object.version,
            }),
        }
    }
    Ok(answer)
}

/// Clears one cell's stored outputs.
///
/// `ended` says whether the run that a kernel's object belongs to is over and wholly stored. It is asked only for an
/// object that names a kernel: a SQL cell's result has nobody to ask and is deleted at the version that was read.
///
/// # Errors
/// [`OutputsError::CellRunning`] for a run that is not over, for an object of a later release, whose kernel cannot be
/// known, and for one that changed between the read and the delete.
pub async fn clear_output(
    store: &dyn OutputStore,
    cell: &CellId,
    ended: &(dyn Fn(&CellId, &KernelOrder) -> bool + Sync),
) -> Result<(), OutputsError> {
    let Some(object) = store.read(cell).await? else {
        return Ok(());
    };
    let may_go = match StoredOutputs::read(&object.bytes) {
        Ok(stored) => stored.kernel.is_none_or(|kernel| ended(cell, &kernel)),
        Err(OutputError::NewerFormat { .. }) => false,
        // Damaged: no writer can go on from it, and a clear is how a person gets rid of it.
        Err(_) => true,
    };
    if !may_go {
        return Err(OutputsError::CellRunning);
    }
    match store.delete(cell, &object.version).await {
        Err(StoreError::Condition) => Err(OutputsError::CellRunning),
        done => Ok(done?),
    }
}

/// Clears every cell's stored outputs and answers the cells that [`clear_output`] refused as running.
///
/// # Errors
/// [`OutputsError::Store`] when the storage does not answer; the cells before that are cleared.
pub async fn clear_outputs(
    store: &dyn OutputStore,
    ended: &(dyn Fn(&CellId, &KernelOrder) -> bool + Sync),
) -> Result<Vec<CellId>, OutputsError> {
    let mut refused = Vec::new();
    for cell in cells(store, None).await? {
        match clear_output(store, &cell, ended).await {
            Ok(()) => {}
            Err(OutputsError::CellRunning) => refused.push(cell),
            Err(e) => return Err(e),
        }
    }
    Ok(refused)
}

/// The one cell asked for, or every cell with an object.
async fn cells(store: &dyn OutputStore, cell: Option<&CellId>) -> Result<Vec<CellId>, StoreError> {
    Ok(match cell {
        Some(cell) => vec![cell.clone()],
        None => store.list().await?.into_iter().map(|e| e.cell).collect(),
    })
}

/// The entry for an object that this release cannot read.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct UnreadableOutput {
    /// The cell.
    pub cell_id: String,
    /// The object's version, for the write that replaces it.
    pub object_version: String,
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "test code")]

    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;
    use crate::MAX_NOTEBOOK_BYTES;

    /// Objects in memory: a cell's bytes and the number of the write that made them.
    #[derive(Default)]
    struct Memory {
        objects: Mutex<BTreeMap<String, (Vec<u8>, u64)>>,
        writes: Mutex<u64>,
        /// Bytes the listing adds, for a notebook near its limit.
        ballast: u64,
        /// Writes this after the next read: another tab, between a read and a delete.
        after_read: Mutex<Option<(CellId, Vec<u8>)>>,
    }

    impl Memory {
        fn put(&self, cell: &CellId, bytes: Vec<u8>) -> String {
            let mut writes = self.writes.lock().unwrap();
            *writes += 1;
            let mut objects = self.objects.lock().unwrap();
            objects.insert(cell.to_string(), (bytes, *writes));
            format!("v{writes}")
        }

        fn version(&self, cell: &CellId) -> Option<String> {
            let objects = self.objects.lock().unwrap();
            objects.get(cell.as_str()).map(|(_, n)| format!("v{n}"))
        }
    }

    impl OutputStore for Memory {
        fn list(&self) -> StoreFuture<'_, Vec<StoredEntry>> {
            let objects = self.objects.lock().unwrap();
            let mut all: Vec<_> = objects
                .iter()
                .map(|(cell, (bytes, _))| StoredEntry {
                    cell: id(cell),
                    bytes: bytes.len() as u64,
                })
                .collect();
            if self.ballast > 0 {
                all.push(StoredEntry {
                    cell: id("ballast"),
                    bytes: self.ballast,
                });
            }
            Box::pin(async move { Ok(all) })
        }

        fn read<'a>(&'a self, cell: &'a CellId) -> StoreFuture<'a, Option<StoredObject>> {
            let found = self
                .objects
                .lock()
                .unwrap()
                .get(cell.as_str())
                .map(|(bytes, n)| StoredObject {
                    bytes: bytes.clone(),
                    version: format!("v{n}"),
                });
            if let Some((cell, bytes)) = self.after_read.lock().unwrap().take() {
                self.put(&cell, bytes);
            }
            Box::pin(async move { Ok(found) })
        }

        fn write<'a>(
            &'a self,
            cell: &'a CellId,
            bytes: Vec<u8>,
            condition: &'a WriteCondition,
        ) -> StoreFuture<'a, String> {
            let answer = if condition.holds(self.version(cell).as_deref()) {
                Ok(self.put(cell, bytes))
            } else {
                Err(StoreError::Condition)
            };
            Box::pin(async move { answer })
        }

        fn delete<'a>(&'a self, cell: &'a CellId, version: &'a str) -> StoreFuture<'a, ()> {
            let answer = match self.version(cell) {
                Some(now) if now != version => Err(StoreError::Condition),
                _ => {
                    self.objects.lock().unwrap().remove(cell.as_str());
                    Ok(())
                }
            };
            Box::pin(async move { answer })
        }
    }

    fn id(text: &str) -> CellId {
        CellId::parse(text).unwrap()
    }

    fn body(execution: &str, state: &str) -> Vec<u8> {
        let hash = krishiv_notebook_format::source_hash("select 1");
        json!({"execution": execution, "source_hash": hash, "state": state, "outputs": []})
            .to_string()
            .into_bytes()
    }

    fn of_kernel(kernel: &str) -> Vec<u8> {
        json!({"format": 1, "execution": "m", "kernel": kernel, "kernel_no": 1, "exec_no": 1, "seq": 0,
            "outputs": []})
        .to_string()
        .into_bytes()
    }

    fn version(text: String) -> WriteCondition {
        WriteCondition::Version(text)
    }

    const CHANGED: OutputsError = OutputsError::Store(StoreError::Condition);

    #[tokio::test]
    async fn the_run_that_started_last_owns_the_object() {
        let (store, cell) = (Memory::default(), id("c"));
        let absent = WriteCondition::Absent;
        let first = write_sql_output(&store, &cell, &body("a", "running"), &absent)
            .await
            .unwrap();
        // A second tab did not know of the first run: it reads and writes once more.
        let again = write_sql_output(&store, &cell, &body("b", "running"), &absent).await;
        assert_eq!(again, Err(CHANGED));
        let on_first = version(first);
        let second = write_sql_output(&store, &cell, &body("b", "running"), &on_first)
            .await
            .unwrap();
        // The older run ends later, and does not replace the newer one.
        let late = write_sql_output(&store, &cell, &body("a", "done"), &on_first).await;
        assert_eq!(late, Err(CHANGED));
        let end = write_sql_output(&store, &cell, &body("b", "done"), &version(second))
            .await
            .unwrap();
        let read = read_outputs(&store, Some(&cell)).await.unwrap();
        assert_eq!(read.cells.len(), 1);
        assert_eq!(read.cells[0].execution, "b");
        assert_eq!(read.cells[0].object_version, end);
    }

    #[tokio::test]
    async fn a_full_notebook_takes_no_more_but_lets_an_object_shrink() {
        let mut store = Memory::default();
        let cell = id("c");
        let long = body("a-much-longer-name-of-a-run", "running");
        let first = write_sql_output(&store, &cell, &long, &WriteCondition::Absent)
            .await
            .unwrap();
        store.ballast = MAX_NOTEBOOK_BYTES;
        let other = write_sql_output(
            &store,
            &id("d"),
            &body("a", "done"),
            &WriteCondition::Absent,
        )
        .await;
        assert_eq!(other, Err(OutputsError::NotebookFull));
        write_sql_output(&store, &cell, &body("a", "done"), &version(first))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_object_that_cannot_be_read_does_not_hide_the_others() {
        let store = Memory::default();
        let bad = store.put(&id("bad"), b"no json".to_vec());
        let newer = store.put(&id("newer"), br#"{"format": 9}"#.to_vec());
        write_sql_output(
            &store,
            &id("good"),
            &body("a", "done"),
            &WriteCondition::Absent,
        )
        .await
        .unwrap();
        let read = read_outputs(&store, None).await.unwrap();
        assert_eq!(read.cells.len(), 1);
        assert_eq!(read.cells[0].cell_id, "good");
        let versions: Vec<_> = read.unreadable.iter().map(|u| &u.object_version).collect();
        assert_eq!(versions, [&bad, &newer]);
        // The next run replaces it.
        write_sql_output(&store, &id("bad"), &body("b", "running"), &version(bad))
            .await
            .unwrap();
        let none = read_outputs(&store, Some(&id("none"))).await.unwrap();
        assert_eq!(none, CellOutputs::default());
    }

    #[tokio::test]
    async fn a_clear_asks_about_a_kernels_object_only() {
        let store = Memory::default();
        store.put(&id("sql"), body_stored());
        store.put(&id("ended"), of_kernel("old"));
        store.put(&id("busy"), of_kernel("now"));
        store.put(&id("damaged"), b"no json".to_vec());
        store.put(&id("newer"), br#"{"format": 9}"#.to_vec());
        let ended = |cell: &CellId, kernel: &KernelOrder| {
            assert_ne!(cell.as_str(), "sql");
            kernel.kernel == "old"
        };
        let refused = clear_outputs(&store, &ended).await.unwrap();
        assert_eq!(refused, [id("busy"), id("newer")]);
        assert_eq!(store.objects.lock().unwrap().len(), 2);
        let one = clear_output(&store, &id("busy"), &ended).await;
        assert_eq!(one, Err(OutputsError::CellRunning));
        assert_eq!(clear_output(&store, &id("sql"), &ended).await, Ok(()));
    }

    #[tokio::test]
    async fn a_clear_never_removes_a_run_that_started_meanwhile() {
        let (store, cell) = (Memory::default(), id("c"));
        store.put(&cell, body_stored());
        *store.after_read.lock().unwrap() = Some((cell.clone(), body_stored()));
        let cleared = clear_output(&store, &cell, &|_, _| true).await;
        assert_eq!(cleared, Err(OutputsError::CellRunning));
        assert_eq!(store.version(&cell).as_deref(), Some("v2"));
    }

    /// A SQL cell's object as it is stored.
    fn body_stored() -> Vec<u8> {
        let sql = SqlOutput::parse(&body("a", "done")).unwrap();
        StoredOutputs::try_from(sql).unwrap().to_bytes().unwrap()
    }
}
