// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The whole file: read, given ids, saved, downloaded.

use std::collections::HashSet;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::cell::{Cell, CellId, CellKey, Language};
use crate::error::{FormatError, ReadOnly, invalid};
use crate::krishiv::{FORMAT_VERSION, KrishivMetadata};

/// The largest file that is saved: 16 MiB.
pub const MAX_SAVED_BYTES: usize = 16 * 1024 * 1024;

/// nbformat's major version.
const MAJOR: u64 = 4;
/// The oldest minor version that is read.
const OLDEST_MINOR: u64 = 4;
/// The minor version that is written: the first one whose cells have ids.
const WRITTEN_MINOR: u64 = 5;
/// How often a source of ids may repeat itself before [`Document::give_new_ids`] gives up.
const ID_ATTEMPTS: usize = 16;

/// What one run of a cell left, for [`Document::to_download`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CellRun {
    /// The outputs, in nbformat's shape.
    pub outputs: Vec<Value>,
    /// The kernel's number of the run.
    pub execution_count: Option<u32>,
}

/// A notebook.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    cells: Vec<Cell>,
    metadata: Map<String, Value>,
    stored_widgets: Option<Value>,
    minor: u64,
    /// Top-level fields that nbformat 4.5 does not have, from a later minor version.
    rest: Map<String, Value>,
    read_only: Option<ReadOnly>,
}

impl Document {
    /// Reads an `.ipynb` file.
    ///
    /// A file larger than [`MAX_SAVED_BYTES`] is read too, and opens read-only: the caller bounds what it loads.
    ///
    /// # Errors
    /// [`FormatError::Invalid`] when the bytes are not a notebook of nbformat 4.4 or later.
    pub fn read(bytes: &[u8]) -> Result<Self, FormatError> {
        // Into a `Value` first: its errors give a line and a column, never the file's text.
        let value = serde_json::from_slice(bytes)
            .map_err(|e| invalid(format!("the file is not JSON: {e}")))?;
        let Value::Object(mut rest) = value else {
            return Err(invalid("the file is not a JSON object"));
        };
        let minor = minor_version(&mut rest)?;
        let mut metadata = match rest.remove("metadata") {
            None => Map::new(),
            Some(Value::Object(metadata)) => metadata,
            Some(_) => return Err(invalid("metadata is not an object")),
        };
        let Some(Value::Array(cells)) = rest.remove("cells") else {
            return Err(invalid("cells is not a list"));
        };
        let mut cells = cells
            .into_iter()
            .enumerate()
            .map(|(position, cell)| Cell::read(position, cell))
            .collect::<Result<Vec<_>, _>>()?;
        if !ids_are_unique(&cells) {
            for cell in &mut cells {
                cell.id = None;
            }
        }
        let read_only = match format_version(&metadata)? {
            version if version > FORMAT_VERSION => Some(ReadOnly::NewerFormat { version }),
            _ if bytes.len() > MAX_SAVED_BYTES => Some(ReadOnly::TooLarge { bytes: bytes.len() }),
            _ => None,
        };
        // Widgets keep the data they show in the notebook's metadata: an output in another place.
        let stored_widgets = metadata.remove("widgets");
        Ok(Self {
            cells,
            metadata,
            stored_widgets,
            minor,
            rest,
            read_only,
        })
    }

    /// The cells, in order.
    #[must_use]
    pub fn cells(&self) -> &[Cell] {
        &self.cells
    }

    /// The notebook's metadata, without the widget state a file may keep there.
    #[must_use]
    pub const fn metadata(&self) -> &Map<String, Value> {
        &self.metadata
    }

    /// The widget state saved in the file. Like [`Cell::stored_outputs`], it is shown only when a person asks for it.
    #[must_use]
    pub const fn stored_widgets(&self) -> Option<&Value> {
        self.stored_widgets.as_ref()
    }

    /// Whether the file came with outputs or widget state.
    #[must_use]
    pub fn has_stored_outputs(&self) -> bool {
        self.stored_widgets.is_some()
            || self
                .cells
                .iter()
                .any(|cell| !cell.stored_outputs().is_empty())
    }

    /// Why the notebook cannot be saved, when it cannot.
    #[must_use]
    pub const fn read_only(&self) -> Option<ReadOnly> {
        self.read_only
    }

    /// Whether the cells have ids; otherwise outputs are kept by place until [`Document::give_new_ids`].
    #[must_use]
    pub fn has_ids(&self) -> bool {
        self.cells.iter().all(|cell| cell.id.is_some())
    }

    /// What the outputs of the cell at `position` are kept under; `None` past the last cell.
    #[must_use]
    pub fn key(&self, position: usize) -> Option<CellKey<'_>> {
        let cell = self.cells.get(position)?;
        Some(cell.id().map_or(CellKey::Position(position), CellKey::Id))
    }

    /// The language of cells that name none: the kernel's (`metadata.kernelspec.language`, else
    /// `metadata.language_info.name`).
    #[must_use]
    pub fn default_language(&self) -> Option<Language> {
        let text = |object: &str, field: &str| self.metadata.get(object)?.get(field)?.as_str();
        text("kernelspec", "language")
            .or_else(|| text("language_info", "name"))
            .map(Language::parse)
    }

    /// The language of this cell: its own, else the notebook's default.
    #[must_use]
    pub fn language_of(&self, cell: &Cell) -> Option<Language> {
        cell.own_language().or_else(|| self.default_language())
    }

    /// `metadata.krishiv`, checked. A notebook that has none gets the defaults. Reading and saving a notebook do not
    /// need it to be right: a mistake in a parameter closes neither.
    ///
    /// # Errors
    /// [`FormatError::Invalid`] naming the field that is wrong.
    pub fn krishiv(&self) -> Result<KrishivMetadata, FormatError> {
        KrishivMetadata::read(self.metadata.get("krishiv"))
    }

    /// Gives every cell a new id from `fresh`.
    ///
    /// # Errors
    /// [`FormatError::NoCellIds`] when `fresh` keeps repeating itself; the document is unchanged then.
    pub fn give_new_ids(&mut self, mut fresh: impl FnMut() -> CellId) -> Result<(), FormatError> {
        let mut seen = HashSet::with_capacity(self.cells.len());
        let mut ids = Vec::with_capacity(self.cells.len());
        for _ in &self.cells {
            let id = std::iter::repeat_with(&mut fresh)
                .take(ID_ATTEMPTS)
                .find(|id| seen.insert(id.clone()))
                .ok_or(FormatError::NoCellIds)?;
            ids.push(id);
        }
        for (cell, id) in self.cells.iter_mut().zip(ids) {
            cell.id = Some(id);
        }
        Ok(())
    }

    /// The file to save: nbformat 4.5 (or the later minor version the file had), with no outputs.
    ///
    /// Fields this crate does not know are kept, but their numbers go through 64 bits: a whole number beyond that becomes
    /// a floating-point one, and the last digit of a floating-point number can change.
    ///
    /// # Errors
    /// [`FormatError::ReadOnly`], [`FormatError::NoCellIds`], or [`FormatError::TooLarge`] for the bytes it would have.
    pub fn to_saved(&self) -> Result<Vec<u8>, FormatError> {
        if let Some(reason) = self.read_only {
            return Err(FormatError::ReadOnly(reason));
        }
        if !self.has_ids() {
            return Err(FormatError::NoCellIds);
        }
        let mut metadata = self.metadata.clone();
        if let Some(Value::Object(krishiv)) = metadata.get_mut("krishiv") {
            krishiv.insert("format_version".into(), FORMAT_VERSION.into());
        }
        let bytes = self.written(metadata, |_| None)?;
        if bytes.len() > MAX_SAVED_BYTES {
            return Err(FormatError::TooLarge { bytes: bytes.len() });
        }
        Ok(bytes)
    }

    /// The file to download, with the outputs `run` gives for each code cell. The outputs the file itself came with are
    /// left out. A read-only notebook can be downloaded; one without ids is written as nbformat 4.4.
    ///
    /// # Errors
    /// [`FormatError::Invalid`] when the notebook cannot be written.
    pub fn to_download(
        &self,
        run: impl FnMut(CellKey<'_>) -> Option<CellRun>,
    ) -> Result<Vec<u8>, FormatError> {
        self.written(self.metadata.clone(), run)
    }

    fn written(
        &self,
        metadata: Map<String, Value>,
        mut run: impl FnMut(CellKey<'_>) -> Option<CellRun>,
    ) -> Result<Vec<u8>, FormatError> {
        let cells = self.cells.iter().enumerate().map(|(position, cell)| {
            let key = cell.id().map_or(CellKey::Position(position), CellKey::Id);
            let CellRun {
                outputs,
                execution_count,
            } = run(key).unwrap_or_default();
            cell.to_value(outputs, execution_count)
        });
        let mut file = self.rest.clone();
        file.insert("cells".into(), cells.collect());
        file.insert("metadata".into(), metadata.into());
        file.insert("nbformat".into(), MAJOR.into());
        let minor = if self.has_ids() {
            self.minor.max(WRITTEN_MINOR)
        } else {
            OLDEST_MINOR
        };
        file.insert("nbformat_minor".into(), minor.into());
        // One space and a last line end: Jupyter's own layout, so that a notebook edited in both has small diffs.
        let mut bytes = Vec::new();
        let layout = serde_json::ser::PrettyFormatter::with_indent(b" ");
        Value::Object(file)
            .serialize(&mut serde_json::Serializer::with_formatter(
                &mut bytes, layout,
            ))
            .map_err(|e| invalid(format!("the notebook cannot be written: {e}")))?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

/// Takes nbformat's version out of the file: 4.4 or later.
fn minor_version(file: &mut Map<String, Value>) -> Result<u64, FormatError> {
    let mut number = |key: &str| {
        let version = file.remove(key).as_ref().and_then(Value::as_u64);
        version.ok_or_else(|| invalid(format!("{key} is missing or not a whole number")))
    };
    match (number("nbformat")?, number("nbformat_minor")?) {
        (MAJOR, minor) if minor >= OLDEST_MINOR => Ok(minor),
        (major, minor) => Err(invalid(format!(
            "the file is nbformat {major}.{minor}; {MAJOR}.{OLDEST_MINOR} or a later {MAJOR}.x is needed"
        ))),
    }
}

fn format_version(metadata: &Map<String, Value>) -> Result<u64, FormatError> {
    match metadata.get("krishiv") {
        None => Ok(FORMAT_VERSION),
        Some(Value::Object(krishiv)) => match krishiv.get("format_version") {
            None => Ok(FORMAT_VERSION),
            Some(version) => version
                .as_u64()
                .filter(|version| *version > 0)
                .ok_or_else(|| {
                    invalid("metadata.krishiv.format_version is not a whole number above 0")
                }),
        },
        Some(_) => Err(invalid("metadata.krishiv is not an object")),
    }
}

fn ids_are_unique(cells: &[Cell]) -> bool {
    let mut seen = HashSet::with_capacity(cells.len());
    cells
        .iter()
        .all(|cell| cell.id().is_some_and(|id| seen.insert(id)))
}
