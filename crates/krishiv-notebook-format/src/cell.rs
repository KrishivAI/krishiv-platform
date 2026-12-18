// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One cell: its id, kind, language and source.

use std::fmt;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::error::{FormatError, invalid};
use crate::outputs;

/// The longest cell id.
const MAX_ID: usize = 64;

/// A cell id: 1 to 64 characters of `[A-Za-z0-9_-]`. It becomes part of an object's path, so nothing else is one.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CellId(String);

impl CellId {
    /// The id this text is, or `None`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let allowed = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        ((1..=MAX_ID).contains(&text.len()) && text.bytes().all(allowed))
            .then(|| Self(text.to_owned()))
    }

    /// The id's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CellId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a cell's outputs are kept under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CellKey<'a> {
    /// The cell's id.
    Id(&'a CellId),
    /// The cell's place, from 0: in a file whose cells have no valid, unique ids.
    Position(usize),
}

/// nbformat's `cell_type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    /// Code in the cell's language.
    Code,
    /// Markdown.
    Markdown,
    /// Text that is neither run nor rendered.
    Raw,
}

impl CellKind {
    const fn text(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Markdown => "markdown",
            Self::Raw => "raw",
        }
    }
}

/// A code cell's language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Language {
    /// SQL, run through the statement API.
    Sql,
    /// Python, run in a kernel.
    Python,
    /// TypeScript.
    TypeScript,
    /// A language that has no kernel here, as the file names it.
    Other(String),
}

impl Language {
    /// The language of this name, in any letter case.
    #[must_use]
    pub fn parse(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "sql" => Self::Sql,
            "python" => Self::Python,
            "typescript" => Self::TypeScript,
            _ => Self::Other(name.to_owned()),
        }
    }
}

/// The hash that tells whether a stored output belongs to the cell's code as it is now: SHA-256 of the source's UTF-8
/// bytes, in 64 lowercase hex digits. The kernel image computes the same one over `execute_request`'s `code`.
#[must_use]
pub fn source_hash(source: &str) -> String {
    Sha256::digest(source.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// One cell of a [`crate::Document`].
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub(crate) id: Option<CellId>,
    kind: CellKind,
    source: String,
    metadata: Map<String, Value>,
    stored_outputs: Vec<Value>,
    /// The fields this crate does not know (a Markdown cell's `attachments` among them), kept as they are.
    rest: Map<String, Value>,
}

impl Cell {
    /// Reads the cell at `position`.
    pub(crate) fn read(position: usize, value: Value) -> Result<Self, FormatError> {
        let wrong = |what: &str| invalid(format!("cells[{position}]{what}"));
        let Value::Object(mut rest) = value else {
            return Err(wrong(" is not an object"));
        };
        let kind = match rest.remove("cell_type").as_ref().and_then(Value::as_str) {
            Some("code") => CellKind::Code,
            Some("markdown") => CellKind::Markdown,
            Some("raw") => CellKind::Raw,
            _ => return Err(wrong(".cell_type is not code, markdown or raw")),
        };
        let source = rest
            .remove("source")
            .and_then(outputs::joined)
            .ok_or_else(|| wrong(".source is not a text or a list of texts"))?;
        let metadata = match rest.remove("metadata") {
            None => Map::new(),
            Some(Value::Object(metadata)) => metadata,
            Some(_) => return Err(wrong(".metadata is not an object")),
        };
        let id = rest
            .remove("id")
            .as_ref()
            .and_then(Value::as_str)
            .and_then(CellId::parse);
        rest.remove("execution_count");
        // A Markdown or raw cell has no outputs; what a file writes there is dropped, not kept as an unknown field.
        let stored_outputs = match (kind, rest.remove("outputs")) {
            (CellKind::Code, Some(Value::Array(stored))) => {
                stored.into_iter().map(outputs::with_joined_text).collect()
            }
            (CellKind::Code, Some(_)) => return Err(wrong(".outputs is not a list")),
            _ => Vec::new(),
        };
        Ok(Self {
            id,
            kind,
            source,
            metadata,
            stored_outputs,
            rest,
        })
    }

    /// The cell as nbformat writes it, with these outputs.
    pub(crate) fn to_value(&self, outputs: Vec<Value>, execution_count: Option<u32>) -> Value {
        let mut cell = self.rest.clone();
        cell.insert("cell_type".into(), self.kind.text().into());
        cell.insert("metadata".into(), self.metadata.clone().into());
        cell.insert("source".into(), outputs::lines(&self.source));
        if let Some(id) = &self.id {
            cell.insert("id".into(), id.as_str().into());
        }
        if self.kind == CellKind::Code {
            cell.insert("outputs".into(), outputs.into());
            cell.insert("execution_count".into(), execution_count.into());
        }
        cell.into()
    }

    /// The cell's id; `None` on every cell of a file whose ids are missing, invalid or repeated.
    #[must_use]
    pub const fn id(&self) -> Option<&CellId> {
        self.id.as_ref()
    }

    /// The cell's kind.
    #[must_use]
    pub const fn kind(&self) -> CellKind {
        self.kind
    }

    /// The cell's text.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The cell's metadata.
    #[must_use]
    pub const fn metadata(&self) -> &Map<String, Value> {
        &self.metadata
    }

    /// The fields other than nbformat 4.5's own; a Markdown cell's `attachments` are here.
    #[must_use]
    pub const fn other_fields(&self) -> &Map<String, Value> {
        &self.rest
    }

    /// The language the cell itself names (`metadata.krishiv.language`).
    /// [`crate::Document::language_of`] adds the notebook's default.
    #[must_use]
    pub fn own_language(&self) -> Option<Language> {
        self.metadata
            .get("krishiv")?
            .get("language")?
            .as_str()
            .map(Language::parse)
    }

    /// The outputs whoever wrote the file saved into it. They are shown only when a person asks for them, with a warning.
    #[must_use]
    pub fn stored_outputs(&self) -> &[Value] {
        &self.stored_outputs
    }
}
